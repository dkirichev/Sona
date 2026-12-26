//! Sending (`cmd::queue`) for accounts with several devices, and to groups: who gets a message
//! that waited while devices came and went, and in what order our own devices get theirs.

use std::sync::atomic::Ordering;
use std::time::Duration;

use client_core::history::{Change, RosterDevice};
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use super::queue_tests::{came_back, ids, out, rows, send, shown, until};
use super::*;
use crate::call::group_test_mesh::Asked;
use crate::call::test_relay::Net;
use crate::cmd::own_order_tests::{device, linked, Linked};

/// Bob on `devices`, as a verified resolve made just now would give him.
pub(in crate::cmd) fn bobs_devices(t: &Linked, seq: u64, devices: Vec<RosterDevice>) {
    let bob = ResolvedDevices {
        primary_key: t.bob_key.clone(),
        roster_seq: Some(seq),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq,
        primary_key: t.bob_key.clone(),
        devices,
    };
    t.client.keep_resolve_for_tests("bob", (bob, update));
}

/// The same for our own account.
pub(in crate::cmd) fn keep_ours(t: &Linked, seq: u64, devices: Vec<RosterDevice>) {
    let alice = ResolvedDevices {
        primary_key: t.alice_key.clone(),
        roster_seq: Some(seq),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq,
        primary_key: t.alice_key.clone(),
        devices,
    };
    t.client.keep_resolve_for_tests("alice", (alice, update));
}

/// A device of Bob's that alice has a session with: its roster row and its mailbox.
pub(crate) async fn bobs_new_device(t: &Linked) -> (RosterDevice, String) {
    let mut ratchet = crypto_core::ratchet::RatchetEngine::new();
    let bundle = ratchet.create_bundle();
    let mut s = t.inner.lock().await;
    let alice = s.account.as_mut().unwrap();
    alice.ratchet().establish_outbound(&bundle).unwrap();
    let id = client_core::callstate::random_call_id();
    let row = device(&id, &ratchet.identity_key());
    (row, t.client.device_mailbox("bob", &id).unwrap())
}

pub(crate) fn to(asked: &Asked, mailbox: &str) -> Vec<String> {
    let posted = asked.posted.lock().unwrap();
    let there: Vec<_> = posted
        .iter()
        .filter(|e| e["to"].as_str() == Some(mailbox))
        .cloned()
        .collect();
    ids(&there)
}

/// Bob links a device while a message to him waits — before it is sealed, and after: the new
/// device gets it too, the others get it once. A device he took off the account in between
/// gets nothing.
#[tokio::test]
async fn a_device_linked_while_a_message_waits_gets_it_and_a_revoked_one_does_not() {
    let t = linked();
    t.keep_routes();
    let (phone, laptop, tablet) = (
        bobs_new_device(&t).await,
        bobs_new_device(&t).await,
        bobs_new_device(&t).await,
    );
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    bobs_devices(&t, 1, vec![primary.clone(), phone.0.clone()]);
    // Typed with no network, and the laptop linked before it is back.
    t.asked.set_net(Net::Down);
    let m = send(&t.inner, "bob", "hi").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        t.inner.lock().await.history.outbox_is_empty(),
        "nothing sealed for devices that could not be asked for"
    );
    let three = vec![primary.clone(), phone.0.clone(), laptop.0.clone()];
    bobs_devices(&t, 2, three);
    // Sealed for three, and the network gone again before any post got through.
    t.asked.hold_posts();
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    // (With the copy for our other device, if that is due already.)
    let mut due = 0;
    until("posting", async || {
        due = t.inner.lock().await.history.outbox_due(now_secs()).len();
        due >= 3 && t.asked.holding.load(Ordering::SeqCst) == due
    })
    .await;
    t.asked.drop_posts(due);
    t.asked.set_net(Net::Down);
    t.asked.let_posts_in();
    until("given up", async || {
        !t.client.mailbox_busy(&laptop.1) && !t.client.mailbox_busy(&phone.1)
    })
    .await;
    // The phone taken off the account, the tablet linked; and time passes.
    bobs_devices(&t, 3, vec![primary, laptop.0.clone(), tablet.0.clone()]);
    {
        let mut s = t.inner.lock().await;
        assert_eq!(s.history.sealed_waiting(&t.bob_key), 1);
        s.history.age_unsent_for_tests(60);
    }
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    out(&t.inner, &m.msg_id).await;
    let bob = identity_hash_for("bob");
    for (whose, mailbox) in [
        ("primary", &bob),
        ("laptop", &laptop.1),
        ("tablet", &tablet.1),
    ] {
        assert_eq!(
            to(&t.asked, mailbox),
            std::slice::from_ref(&m.msg_id),
            "{whose}"
        );
    }
    assert!(to(&t.asked, &phone.1).is_empty(), "revoked");
}

/// Bob's key is another one by the time the message could go: it does not, until the user
/// has accepted the change and sends it again — still as that message.
#[tokio::test]
async fn a_changed_key_stops_what_waits_until_the_user_accepts_it() {
    let t = linked();
    t.keep_routes();
    t.asked.set_net(Net::Down);
    let m = send(&t.inner, "bob", "hi").await;
    let (row, _) = bobs_new_device(&t).await;
    let new_key = row.identity_key.clone();
    let bob = ResolvedDevices {
        primary_key: new_key.clone(),
        roster_seq: None,
        devices: vec![device(client_core::PRIMARY_DEVICE_ID, &new_key)],
        proven: Vec::new(),
    };
    let update = RosterUpdate::Absent {
        primary_key: new_key.clone(),
        binding_seq: 1,
    };
    t.client.keep_resolve_for_tests("bob", (bob, update));
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    let outcome = outcome(&t.inner, &m.msg_id, Duration::from_secs(40)).await;
    assert!(matches!(outcome, Outcome::Failed(why) if why.contains("security code changed")));
    assert!(to(&t.asked, &identity_hash_for("bob")).is_empty());
    // Accepted (what `accept_key_change` does to what waits), and sent again.
    {
        let mut s = t.inner.lock().await;
        s.history.pin_contact("bob", &new_key, false);
        s.history.move_unsent(&t.bob_key, &new_key);
    }
    assert_eq!(shown(&t.inner, &new_key).await, rows(&[("hi", "failed")]));
    retry_send_inner(&t.inner, &m.msg_id).await.unwrap();
    out(&t.inner, &m.msg_id).await;
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), [m.msg_id]);
}

/// Our own linked device gets its copies in the order the messages were sent, each once, and
/// none of a message that failed.
#[tokio::test]
async fn our_linked_device_gets_each_message_once_in_order_and_no_failed_one() {
    let t = linked();
    t.keep_routes();
    let mut sent = Vec::new();
    for text in ["one", "two", "three"] {
        sent.push(send(&t.inner, "bob", text).await.msg_id);
    }
    for id in &sent {
        out(&t.inner, id).await;
    }
    until("our copies", async || {
        to(&t.asked, &t.linked_mailbox).len() == 3
    })
    .await;
    let posted: Vec<_> = {
        let posted = t.asked.posted.lock().unwrap();
        posted
            .iter()
            .filter(|e| e["to"].as_str() == Some(t.linked_mailbox.as_str()))
            .cloned()
            .collect()
    };
    let mut linked = t.linked.lock().await;
    let copies: Vec<_> = posted
        .iter()
        .map(|envelope| {
            let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
            match client_core::decode_frame(&frame, &mut linked) {
                client_core::Decoded::Event { event, .. } => match event {
                    InboundEvent::SelfSentText { msg_id, after, .. } => (msg_id, after),
                    other => panic!("{other:?}"),
                },
                other => panic!("{other:?}"),
            }
        })
        .collect();
    let expected: Vec<_> = sent
        .iter()
        .enumerate()
        .map(|(i, id)| (id.clone(), i.checked_sub(1).map(|b| sent[b].clone())))
        .collect();
    assert_eq!(copies, expected);
    // One that fails takes its waiting copy with it. (It is Bob's that is refused, whatever else
    // is posted meanwhile, as a copy to our own other device.)
    let bob = identity_hash_for("bob");
    t.asked.answer_to(Some((&bob, 400)));
    let no = send(&t.inner, "bob", "no").await;
    let became = outcome(&t.inner, &no.msg_id, Duration::from_secs(40)).await;
    let refused = t.asked.refused.load(Ordering::SeqCst);
    assert!(
        matches!(became, Outcome::Failed(_)),
        "{became:?}, refused {refused} times; bob has {:?}",
        to(&t.asked, &bob)
    );
    assert!(!t.inner.lock().await.history.outbox_holds(&t.linked_mailbox));
}

/// A group message written offline, and an attachment behind it: both go once, in order, to
/// the member and to our own linked device — ours only after the member's is in.
#[tokio::test]
async fn a_group_message_written_offline_goes_out_once_to_everyone() {
    let t = linked();
    t.keep_routes();
    t.asked.set_net(Net::Down);
    let text = cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "all".into(), None)
        .await
        .unwrap();
    let file = cmd::groups::send_to_group(
        &t.inner,
        Draft {
            convo: t.group_id.clone(),
            username: String::new(),
            group: true,
            body: "a.png".into(),
            reply_to: Some(text.msg_id.clone()),
            attachment: Some(
                serde_json::from_value(serde_json::json!({
                    "blob_id": "b", "key": "k", "content_hash": "h", "filename": "a.png",
                    "size": 1, "ts": 1,
                }))
                .unwrap(),
            ),
            sticker: None,
            forwarded: true,
        },
    )
    .await
    .unwrap();
    assert_eq!((text.status, file.status), ("sending", "sending"));
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    out(&t.inner, &text.msg_id).await;
    out(&t.inner, &file.msg_id).await;
    let both = vec![text.msg_id.clone(), file.msg_id.clone()];
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), both);
    until("our copies", async || {
        to(&t.asked, &t.linked_mailbox) == both
    })
    .await;
    let s = t.inner.lock().await;
    let g = s.history.group(&t.group_id).unwrap();
    let stored: Vec<_> = g.messages.iter().filter(|m| !m.system).collect();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1].attachment.as_ref().unwrap().filename, "a.png");
    // It is the answer it was sent as, with what it answers above it.
    let answers = stored[1].answers().expect("an answer");
    let quote = (answers.msg_id.as_str(), answers.preview.as_str());
    assert_eq!(quote, (text.msg_id.as_str(), "all"));
    assert!(stored[1].forwarded && !stored[0].forwarded);
}

/// An account's device that has uploaded no keys: its roster row, and itself.
pub(crate) fn without_keys(of: &str) -> (RosterDevice, Account) {
    let account = crate::call::group_test_mesh::account(of);
    let id = client_core::callstate::random_call_id();
    let row = device(&id, &account.ratchet_ref().identity_key());
    (row, account)
}

/// It has some now: a session with it can be opened.
pub(crate) async fn has_keys(t: &Linked, device: &mut Account) {
    let bundle = device.ratchet().create_bundle();
    let mut s = t.inner.lock().await;
    let alice = s.account.as_mut().unwrap();
    alice.ratchet().establish_outbound(&bundle).unwrap();
}

/// What reached `mailbox`, opened there: texts, in the order they came.
fn texts(asked: &Asked, mailbox: &str, account: &mut Account) -> Vec<String> {
    let posted = asked.posted.lock().unwrap().clone();
    let theirs = posted.iter().filter(|e| e["to"].as_str() == Some(mailbox));
    let opened = theirs.map(|envelope| {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, account) {
            client_core::Decoded::Event { event, .. } => match event {
                InboundEvent::Message { body, .. }
                | InboundEvent::GroupMessage { body, .. }
                | InboundEvent::SelfSentText { body, .. } => body,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    });
    opened.collect()
}

/// Bob is linking a device: it is in his roster, and its keys are not at the relay yet. His
/// phone gets what is said meanwhile at once. The new device gets it as soon as it has keys —
/// as it is then, in order, each once — also after a restart.
#[tokio::test]
async fn a_device_without_keys_holds_up_nobody_and_gets_its_copies_later() {
    let t = linked();
    t.keep_routes();
    let (row, mut laptop) = without_keys("bob");
    let mailbox = t.client.device_mailbox("bob", &row.device_id).unwrap();
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    let bobs = vec![primary, row];
    bobs_devices(&t, 1, bobs.clone());
    let mut sent = Vec::new();
    for text in ["one", "two", "three", "four"] {
        let m = send(&t.inner, "bob", text).await;
        out(&t.inner, &m.msg_id).await;
        sent.push(m.msg_id);
    }
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), sent);
    assert!(to(&t.asked, &mailbox).is_empty());
    {
        let mut s = t.inner.lock().await;
        assert!(s
            .history
            .edit_local(&t.bob_key, &Change::edit(&sent[1], "two, edited"), ""));
        s.history.delete_message(&t.bob_key, &sent[2]);
        s.persist().unwrap();
        s.history = s.read_history(s.account.as_ref().unwrap());
        assert!(s.history.owes(&laptop.ratchet_ref().identity_key()));
    }
    has_keys(&t, &mut laptop).await;
    t.keep_our_route();
    bobs_devices(&t, 1, bobs);
    let five = send(&t.inner, "bob", "five").await;
    out(&t.inner, &five.msg_id).await;
    until("its copies", async || to(&t.asked, &mailbox).len() >= 4).await;
    assert_eq!(
        texts(&t.asked, &mailbox, &mut laptop),
        ["one", "two, edited", "four", "five"]
    );
    let s = t.inner.lock().await;
    assert!(!s.history.owes(&laptop.ratchet_ref().identity_key()));
}

/// A device of our own was approved and never finished linking: what is sent to anyone goes to
/// everybody else. When it is heard from after all, it gets what it missed, in a group as well.
#[tokio::test]
async fn our_own_device_without_keys_gets_its_copies_when_it_is_heard_from() {
    let t = linked();
    t.keep_routes();
    let (row, mut tablet) = without_keys("alice");
    let mailbox = t.client.device_mailbox("alice", &row.device_id).unwrap();
    let mut devices = t.devices.clone();
    devices.push(row);
    let keep = || {
        t.keep_routes();
        keep_ours(&t, 2, devices.clone());
    };
    keep();
    let hi = send(&t.inner, "bob", "hi").await;
    out(&t.inner, &hi.msg_id).await;
    let all = cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "all".into(), None);
    out(&t.inner, &all.await.unwrap().msg_id).await;
    until("our laptop's copies", async || {
        to(&t.asked, &t.linked_mailbox).len() == 2
    })
    .await;
    assert!(to(&t.asked, &mailbox).is_empty());
    // Nor is it missed by a read receipt: the others get theirs.
    let before = (
        to(&t.asked, &identity_hash_for("bob")).len(),
        to(&t.asked, &t.linked_mailbox).len(),
    );
    t.inner.lock().await.history.record(
        &t.bob_key,
        Direction::Incoming,
        "from-bob",
        "hey",
        now_secs(),
    );
    t.inner.lock().await.prefs.send_receipts = true;
    keep();
    cmd::receipts::mark_seen_inner(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    until("bob's receipt, and our laptop's", async || {
        to(&t.asked, &identity_hash_for("bob")).len() == before.0 + 1
            && to(&t.asked, &t.linked_mailbox).len() == before.1 + 1
    })
    .await;
    // Linked at last: it says hello.
    let hello = {
        let mut s = t.inner.lock().await;
        let bundle = s.account.as_mut().unwrap().ratchet().create_bundle();
        tablet.ratchet().establish_outbound(&bundle).unwrap();
        let me = contact_for("alice", &t.alice_key);
        let mut signal = t
            .client
            .prepare_typing_fanout(&mut tablet, &History::new(), &me, true)
            .unwrap();
        serde_json::json!({ "type": "message", "envelope": signal.remove(0) }).to_string()
    };
    keep();
    let taken = {
        let mut s = t.inner.lock().await;
        crate::receive::take(&mut s, &t.client, &mut [hello].into()).unwrap()
    };
    assert_eq!(taken.owed.len(), 2);
    for (convo, group) in taken.owed {
        kick(&t.inner, &convo, group);
    }
    until("its copies", async || to(&t.asked, &mailbox).len() == 2).await;
    let mut got = texts(&t.asked, &mailbox, &mut tablet);
    got.sort();
    assert_eq!(got, ["all", "hi"]);
}

/// More is owed than is ever queued at once: it all arrives, in order.
#[tokio::test]
async fn a_device_that_missed_a_lot_gets_all_of_it() {
    let t = linked();
    let (row, mut laptop) = without_keys("bob");
    let mailbox = t.client.device_mailbox("bob", &row.device_id).unwrap();
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    let bobs = vec![primary, row];
    let keep = || {
        t.keep_our_route();
        bobs_devices(&t, 1, bobs.clone());
    };
    keep();
    let n = 2 * client_core::multidevice::OWED_AT_ONCE + 5;
    let all: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
    let mut last = String::new();
    for text in &all {
        last = send(&t.inner, "bob", text).await.msg_id;
        keep();
    }
    out(&t.inner, &last).await;
    has_keys(&t, &mut laptop).await;
    keep();
    let owed = super::super::owed::look(&mut *t.inner.lock().await, now_secs() + 3600);
    for (convo, group) in owed {
        kick(&t.inner, &convo, group);
    }
    until("all of it", async || {
        keep();
        to(&t.asked, &mailbox).len() == n
    })
    .await;
    assert_eq!(texts(&t.asked, &mailbox, &mut laptop), all);
}

/// Something new is said while a device still has much to get that it missed: there it comes
/// after that. Everybody else has it at once. So it is for a contact's device and for one of ours,
/// in a chat and in a group.
#[tokio::test]
async fn what_is_new_comes_after_what_a_device_missed() {
    for group in [false, true] {
        let t = linked();
        let (bobs, mut laptop) = without_keys("bob");
        let (ours, mut tablet) = without_keys("alice");
        let laptops = t.client.device_mailbox("bob", &bobs.device_id).unwrap();
        let tablets = t.client.device_mailbox("alice", &ours.device_id).unwrap();
        let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
        let (bobs, mut alices) = (vec![primary, bobs], t.devices.clone());
        alices.push(ours);
        let keep = || {
            bobs_devices(&t, 1, bobs.clone());
            keep_ours(&t, 2, alices.clone());
        };
        let say = async |text: &str| {
            keep();
            let sent = match group {
                false => send(&t.inner, "bob", text).await,
                true => {
                    cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), text.into(), None)
                        .await
                        .unwrap()
                }
            };
            sent.msg_id
        };
        let mut all: Vec<String> = (0..30).map(|i| format!("m{i}")).collect();
        assert!(all.len() > client_core::multidevice::OWED_AT_ONCE);
        let mut last = String::new();
        for text in &all {
            last = say(text).await;
        }
        keep();
        out(&t.inner, &last).await;
        has_keys(&t, &mut laptop).await;
        has_keys(&t, &mut tablet).await;
        for text in ["new", "newer"] {
            all.push(text.into());
            let sent = say(text).await;
            out(&t.inner, &sent).await;
        }
        let bob = identity_hash_for("bob");
        assert_eq!(
            to(&t.asked, &bob).len(),
            all.len(),
            "his phone waits for nothing"
        );
        for (mailbox, account) in [(&laptops, &mut laptop), (&tablets, &mut tablet)] {
            until("all of it", async || {
                keep();
                to(&t.asked, mailbox).len() >= all.len()
            })
            .await;
            assert_eq!(texts(&t.asked, mailbox, account), all, "group: {group}");
            let s = t.inner.lock().await;
            assert!(!s.history.owes(&account.ratchet_ref().identity_key()));
        }
    }
}

/// A recipient the relay has no keys for at all: the message waits for them, and fails when that
/// has been so for minutes — minutes in which the relay said so, not in which it could not be
/// asked.
#[tokio::test]
async fn a_recipient_without_any_keys_is_waited_for() {
    let t = linked();
    t.keep_our_route();
    {
        let mut s = t.inner.lock().await;
        s.account
            .as_mut()
            .unwrap()
            .ratchet()
            .remove_sessions(&t.bob_key);
    }
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    bobs_devices(&t, 1, vec![primary]);
    let m = send(&t.inner, "bob", "hi").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting = rows(&[("hi", "sending")]);
    assert_eq!(shown(&t.inner, &t.bob_key).await, waiting);
    let over = round(&t.inner, &t.bob_key, false, true).await;
    assert!(matches!(over, Round::Idle));
    let Outcome::Failed(why) = outcome(&t.inner, &m.msg_id, Duration::from_secs(5)).await else {
        panic!("it cannot go");
    };
    assert!(why.contains("no keys for bob"), "{why}");

    let (start, sec) = (tokio::time::Instant::now(), Duration::from_secs);
    let mut keyless = Keyless::default();
    for at in [0, 30, 60, 90] {
        keyless.told(start + sec(at));
    }
    keyless.not_asked();
    keyless.told(start + sec(3600));
    assert_eq!(keyless.so_far, sec(90), "an hour without network");
    keyless.told(start + sec(9000));
    assert_eq!(keyless.so_far, sec(150), "a night asleep");
    for at in [9030, 9060] {
        keyless.told(start + sec(at));
        assert!(!keyless.long_enough());
    }
    keyless.told(start + sec(9090));
    assert!(keyless.long_enough());
}

/// What the chat list says last: a message on its way, not one that failed a while ago.
#[tokio::test]
async fn the_chat_list_shows_a_waiting_message_and_not_an_old_failed_one() {
    let t = linked();
    let mut s = t.inner.lock().await;
    let peer = t.bob_key.clone();
    let row = |s: &Session| {
        let last = s.history.last_message(&peer).unwrap();
        ConvView {
            kind: "chat",
            peer: peer.clone(),
            username: "bob".into(),
            last_body: last.body.clone(),
            last_ts: last.shown_at(),
            last_arrived: last.arrived_at(),
            last_outgoing: false,
            verified: true,
            timer_secs: None,
            has_messages: true,
            not_sent: false,
            unread: 0,
            last_attachment: false,
            last_voice: false,
            pinned: false,
            muted_until: None,
            nickname: None,
            blocked: false,
            avatar: None,
            avatar_tag: None,
            members: 0,
            archived: false,
            manual_unread: false,
            note: false,
        }
        .with_unsent(&s.history)
        .last_body
    };
    let theirs = |s: &mut Session, id: &str, at: u64| {
        s.history
            .record_full(&peer, Direction::Incoming, id, id, at, None, None);
    };
    theirs(&mut s, "before", now_secs() - 60);
    let draft = Draft {
        convo: peer.clone(),
        username: "bob".into(),
        group: false,
        body: "mine".into(),
        reply_to: None,
        attachment: None,
        sticker: None,
        forwarded: false,
    };
    let _ = enqueue(&mut s, draft).unwrap();
    assert_eq!(row(&s), "mine");
    s.history.fail_unsent(&peer, "no");
    theirs(&mut s, "after", now_secs() + 60);
    assert_eq!(row(&s), "after");
}

/// The disk will not take what was sealed: none of it is posted — a restart would use its keys
/// a second time — and the message says so. Sent again once the disk does, it goes out.
#[tokio::test]
async fn nothing_is_posted_that_is_not_on_the_disk() {
    let t = linked();
    t.keep_routes();
    t.asked.set_net(Net::Down);
    let m = send(&t.inner, "bob", "hi").await;
    let beside = crate::privfile::beside(&t.inner.lock().await.history_path());
    std::fs::create_dir(&beside).unwrap();
    // The write takes its time, and somebody looks for something to post meanwhile.
    let (inner, client) = (t.inner.clone(), t.client.clone());
    crate::privfile::steps::look(beside.parent().unwrap(), move || {
        spawn_outbox_drain(inner.clone(), client.clone(), 0);
        std::thread::sleep(Duration::from_millis(300));
    });
    t.asked.set_net(Net::Up);
    t.keep_routes();
    came_back(&t.inner).await;
    let Outcome::Failed(why) = outcome(&t.inner, &m.msg_id, Duration::from_secs(30)).await else {
        panic!("it was not saved");
    };
    assert!(why.contains("could not be saved"), "{why}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(t.asked.posted.lock().unwrap().is_empty());
    std::fs::remove_dir(&beside).unwrap();
    t.keep_routes();
    retry_send_inner(&t.inner, &m.msg_id).await.unwrap();
    out(&t.inner, &m.msg_id).await;
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), [m.msg_id]);
}

/// A thread with what is only typed: one that failed stays where it was written, one that
/// waits is last. A failed one from above the shown window is not pulled into it.
#[tokio::test]
async fn a_failed_message_stays_where_it_was_written() {
    let t = linked();
    let mut s = t.inner.lock().await;
    let peer = t.bob_key.clone();
    let now = now_secs();
    for (id, at) in [("one", now - 60), ("two", now - 40), ("three", now - 20)] {
        s.history
            .record_full(&peer, Direction::Incoming, id, id, at, None, None);
    }
    let shown = s.history.messages(&peer);
    let place = |from: usize, typed: &[(u64, bool, &'static str)]| {
        let rows = shown[from..].iter().map(|m| m.body.clone()).collect();
        let typed = typed.iter().map(|(typed_at, failed, body)| Typed {
            typed_at: *typed_at,
            failed: *failed,
            row: body.to_string(),
        });
        place_typed(rows, &shown[from..], from > 0, typed).join(" ")
    };
    let typed = [
        (now - 50, true, "FAILED"),
        (now - 50, true, "FAILED-TOO"),
        (now - 45, false, "waiting"),
        (now, true, "failed-now"),
    ];
    assert_eq!(
        place(0, &typed),
        "one FAILED FAILED-TOO two three failed-now waiting"
    );
    assert_eq!(place(1, &typed), "two three failed-now waiting");
    // Written before anything else here: first, if this is the thread's beginning.
    let first = [(now - 90, true, "FAILED")];
    assert_eq!(place(0, &first), "FAILED one two three");
    assert_eq!(place(1, &first), "two three");
    // The window is stretched to where one that failed is.
    let draft = Draft {
        convo: peer.clone(),
        username: "bob".into(),
        group: false,
        body: "mine".into(),
        reply_to: None,
        attachment: None,
        forwarded: false,
        sticker: None,
    };
    let _ = enqueue(&mut s, draft).unwrap(); // (nothing here is written)
    s.history
        .record_full(&peer, Direction::Incoming, "x", "x", now + 60, None, None);
    let reach = |s: &Session| first_for_failed(&s.history, &peer, s.history.messages(&peer));
    assert_eq!(reach(&s), None, "it only waits");
    s.history.fail_unsent(&peer, "no");
    assert_eq!(reach(&s), Some(2));
}
