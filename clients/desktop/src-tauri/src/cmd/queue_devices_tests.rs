//! Sending (`cmd::queue`) for accounts with several devices, and to groups: who gets a message
//! that waited while devices came and went, and in what order our own devices get theirs.

use std::sync::atomic::Ordering;
use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use super::queue_tests::{came_back, ids, out, rows, send, shown, until, until_asked};
use super::*;
use crate::call::group_test_mesh::Asked;
use crate::call::test_relay::Net;
use crate::cmd::own_order_tests::{device, linked, Linked};

/// Bob on `devices`, as a verified resolve made just now would give him.
pub(super) fn bobs_devices(t: &Linked, seq: u64, devices: Vec<RosterDevice>) {
    let bob = ResolvedDevices {
        primary_key: t.bob_key.clone(),
        roster_seq: Some(seq),
        devices: devices.clone(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq,
        primary_key: t.bob_key.clone(),
        devices,
    };
    t.client.keep_resolve_for_tests("bob", (bob, update));
}

/// A device of Bob's that alice has a session with: its roster row and its mailbox.
pub(super) async fn bobs_new_device(t: &Linked) -> (RosterDevice, String) {
    let mut ratchet = crypto_core::ratchet::RatchetEngine::new();
    let bundle = ratchet.create_bundle();
    let mut s = t.inner.lock().await;
    let alice = s.account.as_mut().unwrap();
    alice.ratchet().establish_outbound(&bundle).unwrap();
    let id = client_core::callstate::random_call_id();
    let row = device(&id, &ratchet.identity_key());
    (row, t.client.device_mailbox("bob", &id).unwrap())
}

pub(super) fn to(asked: &Asked, mailbox: &str) -> Vec<String> {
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
    until_asked("posting", &t.asked, |a| a.holding.load(Ordering::SeqCst), 3).await;
    t.asked.drop_posts(3);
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
    // One that fails takes its waiting copy with it.
    t.asked.reject_posts(1);
    let no = send(&t.inner, "bob", "no").await;
    assert!(matches!(
        outcome(&t.inner, &no.msg_id, Duration::from_secs(40)).await,
        Outcome::Failed(_)
    ));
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
    assert!(stored[1].forwarded && !stored[0].forwarded);
}

/// Bob is linking a device: it is in his roster, and its keys are not at the relay yet. A
/// message waits for them — however often it is tried meanwhile — and goes once they are.
#[tokio::test]
async fn a_device_whose_keys_are_not_there_yet_is_waited_for() {
    let t = linked();
    t.keep_routes();
    let mut account = crate::call::group_test_mesh::account("bob");
    let id = client_core::callstate::random_call_id();
    let new = device(&id, &account.ratchet_ref().identity_key());
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    bobs_devices(&t, 1, vec![primary, new]);
    let m = send(&t.inner, "bob", "hi").await;
    for _ in 0..8 {
        kick(&t.inner, &t.bob_key, false);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        shown(&t.inner, &t.bob_key).await,
        rows(&[("hi", "sending")])
    );
    // Its keys are there: the session opens.
    {
        let bundle = account.ratchet().create_bundle();
        let mut s = t.inner.lock().await;
        let alice = s.account.as_mut().unwrap();
        alice.ratchet().establish_outbound(&bundle).unwrap();
    }
    came_back(&t.inner).await;
    out(&t.inner, &m.msg_id).await;
    let mailbox = t.client.device_mailbox("bob", &id).unwrap();
    assert_eq!(to(&t.asked, &mailbox), std::slice::from_ref(&m.msg_id));
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), [m.msg_id]);
}

/// A device of our own was approved and never finished linking. What is sent to anyone fails for
/// it in the end, and says whose device it is.
#[tokio::test]
async fn our_own_device_without_keys_is_not_called_theirs() {
    let t = linked();
    t.keep_routes();
    let ghost = crate::call::group_test_mesh::account("alice");
    let id = client_core::callstate::random_call_id();
    let mut devices = t.devices.clone();
    devices.push(device(&id, &ghost.ratchet_ref().identity_key()));
    let alice = ResolvedDevices {
        primary_key: t.alice_key.clone(),
        roster_seq: Some(2),
        devices: devices.clone(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 2,
        primary_key: t.alice_key.clone(),
        devices,
    };
    t.client.keep_resolve_for_tests("alice", (alice, update));
    let m = send(&t.inner, "bob", "hi").await;
    // (As its task does after four minutes.)
    let over = round(&t.inner, &t.bob_key, false, true).await;
    assert!(matches!(over, Round::Idle));
    let Outcome::Failed(why) = outcome(&t.inner, &m.msg_id, Duration::from_secs(5)).await else {
        panic!("it cannot go");
    };
    assert!(
        why.contains("your own device") && why.contains(&id[..10]),
        "{why}"
    );
    assert!(
        why.contains("Settings → Devices") && !why.contains("bob"),
        "{why}"
    );
    // Theirs is said to be theirs.
    let route = |name| {
        let device = client_core::multidevice::DeviceRoute {
            device_id: id.clone(),
            identity_key: String::new(),
            mailbox: String::new(),
        };
        (name, device)
    };
    let why = why_keyless(&[route("bob")], "alice").unwrap();
    assert!(
        why.contains("bob's devices") && !why.contains("your own"),
        "{why}"
    );
    let both = why_keyless(&[route("bob"), route("alice")], "alice").unwrap();
    assert!(both.contains("your own"), "{both}");
    assert_eq!(why_keyless(&[], "alice"), None);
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
            unread: 0,
            last_attachment: false,
            last_voice: false,
            pinned: false,
            muted_until: None,
            nickname: None,
            blocked: false,
            avatar: None,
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
        forwarded: false,
    };
    enqueue(&mut s, draft).unwrap();
    assert_eq!(row(&s), "mine");
    s.history.fail_unsent(&peer, "no");
    theirs(&mut s, "after", now_secs() + 60);
    assert_eq!(row(&s), "after");
}
