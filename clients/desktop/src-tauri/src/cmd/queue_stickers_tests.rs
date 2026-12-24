//! A sticker goes the way of a text: recorded at once, out by itself, once — and with its
//! picture, to every device, whenever that is.

use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::sticker::{Sticker, FALLBACK};

use super::queue_devices_tests::{bobs_devices, bobs_new_device, has_keys, to, without_keys};
use super::queue_tests::{came_back, ended, key_of, out, pair, restarted, until};
use super::*;
use crate::call::test_relay::Net;
use crate::cmd::own_order_tests::{device, linked};
use crate::cmd::stickers::send_sticker_inner;
use crate::stickers::tests::picture;

#[path = "queue_lock_tests.rs"]
mod queue_lock_tests;

/// `picture(seed)` in the collection.
pub(crate) async fn have(inner: &Arc<Mutex<Session>>, seed: u8) -> Sticker {
    let s = inner.lock().await;
    let sticker = picture(seed);
    s.keep_sticker(&sticker.webp).unwrap();
    s.add_my_sticker(sticker.reference()).unwrap();
    sticker
}

fn opened(envelope: &serde_json::Value, account: &mut Account) -> InboundEvent {
    let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
    match client_core::decode_frame(&frame, account) {
        client_core::Decoded::Event { event, .. } => event,
        other => panic!("{other:?}"),
    }
}

/// Sent with no network, through a restart, taken out of the collection meanwhile: it goes
/// out once, with its picture, and is a sticker at both ends.
#[tokio::test]
async fn a_sticker_written_offline_survives_a_restart_and_arrives_with_its_picture() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let sticker = have(&owner.inner, 1).await;
    let id = sticker.reference().hash;
    owner.asked.set_net(Net::Down);
    // While nobody can say whether the relay knows of devices, nothing is sealed: the picture
    // is looked for only after the restart.
    owner.inner.lock().await.prefs.relay_multi_device = None;
    send_sticker_inner(&owner.inner, pair.peer_name, None, &id, None)
        .await
        .unwrap();
    {
        let s = owner.inner.lock().await;
        let row = MsgView::from(s.history.unsealed(&peer).next().unwrap());
        assert_eq!((row.status, &*row.body), ("sending", "Sticker"));
        assert_eq!(row.sticker.unwrap().id, id);
        s.remove_my_sticker(&id).unwrap();
    }
    let again = restarted(owner).await;
    ended(&owner.inner).await;
    owner.asked.set_net(Net::Up);
    let msg_id = {
        let mut s = again.lock().await;
        s.prefs.relay_multi_device = Some(false);
        let mut waiting = s.history.unsealed(&peer);
        waiting.next().unwrap().msg_id.clone()
    };
    came_back(&again).await;
    out(&again, &msg_id).await;
    let mut posted = owner.take_posted();
    posted.dedup();
    assert_eq!(posted.len(), 1);

    // At the other end.
    let mut s = pair.peer.inner.lock().await;
    let mut event = opened(&posted[0], s.account.as_mut().unwrap());
    crate::stickers::take_in(&s, &mut event);
    s.history.apply(&event);
    s.persist().unwrap();
    let from = event.sender_identity_key().to_string();
    let row = MsgView::from(s.history.message(&from, &msg_id).unwrap());
    assert_eq!((row.direction, &*row.body), ("incoming", "Sticker"));
    assert_eq!(row.sticker.as_ref().unwrap().id, id);
    assert_eq!(s.sticker_picture(&id).unwrap().read(), Some(sticker.webp));
    let plan = notif_for_event(&s.history, &event, "sender_message", "me").unwrap();
    assert_eq!(plan.body, "Sticker");

    // And here, now in its thread. Its picture stays for that, and goes with it.
    let mut s = again.lock().await;
    assert!(s.history.message(&peer, &msg_id).unwrap().sticker.is_some());
    assert!(s.sticker_picture(&id).unwrap().read().is_some());
    s.history.delete_message(&peer, &msg_id);
    s.persist().unwrap();
    assert!(s.sticker_picture(&id).unwrap().read().is_none());
}

/// A reply to a sticker, and with one; and a sticker forwarded.
#[tokio::test]
async fn a_sticker_is_quoted_by_name_and_cannot_be_edited() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let id = have(&owner.inner, 1).await.reference().hash;
    send_sticker_inner(&owner.inner, pair.peer_name, None, &id, None)
        .await
        .unwrap();
    let sent = async || {
        let s = owner.inner.lock().await;
        let last = s.history.messages(&peer).last();
        last.map(|m| (m.msg_id.clone(), m.reply.clone()))
    };
    until("in its thread", async || sent().await.is_some()).await;
    let (first, _) = sent().await.unwrap();
    out(&owner.inner, &first).await;
    send_sticker_inner(&owner.inner, pair.peer_name, None, &id, Some(first.clone()))
        .await
        .unwrap();
    until("the reply too", async || {
        sent().await.is_some_and(|(id, _)| id != first)
    })
    .await;
    let (_, reply) = sent().await.unwrap();
    assert_eq!(reply.unwrap().preview, "Sticker");
    let refused = cmd::chat::edit_inner(&owner.inner, pair.peer_name, &peer, &first, "words").await;
    assert_eq!(refused.unwrap_err(), cmd::stickers::NO_WORDS);
    let unknown = "0".repeat(64);
    let missing = send_sticker_inner(&owner.inner, pair.peer_name, None, &unknown, None).await;
    assert!(missing.is_err());
}

/// Its picture gone from the disk before it went: said so, on the message, and the messages
/// after it go.
#[tokio::test]
async fn a_sticker_without_its_picture_fails_alone() {
    let t = linked();
    let id = have(&t.inner, 1).await.reference().hash;
    // (Nothing is sealed before the relay has been asked for devices.)
    t.asked.set_net(Net::Down);
    send_sticker_inner(&t.inner, "bob", None, &id, None)
        .await
        .unwrap();
    let text = super::queue_tests::send(&t.inner, "bob", "after it").await;
    let dir = t.inner.lock().await.stickers_dir();
    crate::stickers::wipe(&dir);
    t.keep_routes();
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    out(&t.inner, &text.msg_id).await;
    let s = t.inner.lock().await;
    let sticker = s.history.unsealed(&t.bob_key).next().expect("still here");
    let why = sticker.failed.clone().expect("failed");
    assert!(why.contains("picture is not on this device"), "{why}");
}

/// To a group with eighteen devices in it, and a linked one of ours: every one gets the picture.
#[tokio::test]
async fn a_sticker_reaches_every_device_of_a_group() {
    let t = linked();
    t.inner.lock().await.prefs.relay_multi_device = Some(true);
    let mut bobs: Vec<RosterDevice> = vec![device(client_core::PRIMARY_DEVICE_ID, &t.bob_key)];
    while bobs.len() < 18 {
        bobs.push(bobs_new_device(&t).await.0);
    }
    let sticker = have(&t.inner, 1).await;
    let keep = async {
        loop {
            t.keep_our_route();
            bobs_devices(&t, 1, bobs.clone());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let id = sticker.reference().hash;
    let sent = async {
        send_sticker_inner(&t.inner, "", Some(t.group_id.clone()), &id, None)
            .await
            .unwrap();
        until("in with every one", async || {
            t.asked.posted.lock().unwrap().len() == 19
        })
        .await;
    };
    tokio::select! { () = keep => unreachable!(), () = sent => {} }
    let posted = t.asked.posted.lock().unwrap().clone();
    let ours = posted.iter().find(|e| e["to"] == t.linked_mailbox.as_str());
    let mut linked = t.linked.lock().await;
    let mut event = opened(ours.unwrap(), &mut linked);
    assert_eq!(event.sticker_mut().unwrap().take(), Some(sticker));
    let InboundEvent::GroupMessage { body, .. } = event else {
        panic!("{event:?}")
    };
    assert_eq!(body, FALLBACK);
}

/// A note to oneself: here at once, and with its picture on our other device.
#[tokio::test]
async fn a_sticker_as_a_note_reaches_our_other_device() {
    let t = linked();
    let sticker = have(&t.inner, 1).await;
    // (Whose devices are whose is only taken as known for seconds: asked for last.)
    t.keep_routes();
    let note = client_core::NOTE_TO_SELF_PEER;
    send_sticker_inner(&t.inner, note, None, &sticker.reference().hash, None)
        .await
        .unwrap();
    let last = async || {
        let s = t.inner.lock().await;
        s.history.last_message(note).and_then(|m| m.sticker.clone())
    };
    assert_eq!(last().await, Some(sticker.reference()));
    until("its copy", async || {
        !t.asked.posted.lock().unwrap().is_empty()
    })
    .await;
    let copy = t.asked.posted.lock().unwrap()[0].clone();
    let mut event = opened(&copy, &mut *t.linked.lock().await);
    assert_eq!(event.sticker_mut().unwrap().take(), Some(sticker));
}

/// A device that had no keys when the sticker was sent gets it with its picture once it has some
/// — and one whose picture is lost here all the same as the words that stand for it, so that
/// what came after it is not held up.
#[tokio::test]
async fn a_sticker_a_device_is_owed_comes_with_its_picture() {
    let t = linked();
    let (kept, lost) = (have(&t.inner, 1).await, have(&t.inner, 2).await);
    let (row, mut laptop) = without_keys("bob");
    let mailbox = t.client.device_mailbox("bob", &row.device_id).unwrap();
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    let bobs = vec![primary, row];
    t.keep_routes();
    bobs_devices(&t, 1, bobs.clone());
    for sticker in [&lost, &kept] {
        send_sticker_inner(&t.inner, "bob", None, &sticker.reference().hash, None)
            .await
            .unwrap();
    }
    let after = super::queue_tests::send(&t.inner, "bob", "after them").await;
    out(&t.inner, &after.msg_id).await;
    {
        let mut s = t.inner.lock().await;
        assert!(s.history.owes(&laptop.ratchet_ref().identity_key()));
        let theirs = s.stickers.picture_file(&lost.reference().hash);
        std::fs::remove_file(theirs).unwrap();
        s.history = s.read_history(s.account.as_ref().unwrap());
    }
    has_keys(&t, &mut laptop).await;
    t.keep_our_route();
    bobs_devices(&t, 1, bobs);
    let last = super::queue_tests::send(&t.inner, "bob", "now").await;
    out(&t.inner, &last.msg_id).await;
    until("its copies", async || to(&t.asked, &mailbox).len() >= 4).await;
    let posted = t.asked.posted.lock().unwrap().clone();
    let theirs = posted.iter().filter(|e| e["to"] == mailbox.as_str());
    let got: Vec<(String, Option<Sticker>)> = theirs
        .map(|envelope| {
            let mut event = opened(envelope, &mut laptop);
            let sticker = event.sticker_mut().unwrap().take();
            let InboundEvent::Message { body, .. } = event else {
                panic!("{event:?}")
            };
            (body, sticker)
        })
        .collect();
    let words = |words: &str| (words.to_string(), None);
    assert_eq!(
        got,
        [
            words(FALLBACK),
            (FALLBACK.to_string(), Some(kept)),
            words("after them"),
            words("now")
        ]
    );
    let s = t.inner.lock().await;
    assert!(!s.history.owes(&laptop.ratchet_ref().identity_key()));
}

/// The process may end between any two writes: a message with a sticker that the disk has has
/// its picture there too, whether it has just come or is about to be gone.
#[tokio::test]
async fn whatever_the_history_on_the_disk_shows_has_its_picture() {
    let pair = pair().await;
    let owner = &pair.owner;
    let sticker = have(&owner.inner, 1).await;
    let hash = sticker.reference().hash;
    send_sticker_inner(&owner.inner, pair.peer_name, None, &hash, None)
        .await
        .unwrap();
    until("sent", async || {
        !owner.asked.posted.lock().unwrap().is_empty()
    })
    .await;
    let posted = owner.take_posted().remove(0);
    let frame = serde_json::json!({ "type": "message", "envelope": posted }).to_string();

    let peer = &pair.peer;
    let from = owner.key.clone();
    let shows = async |inner: &Arc<Mutex<Session>>| {
        let s = inner.lock().await;
        let shown = s.history.messages(&from).last();
        let shown = shown.and_then(|m| m.sticker.clone());
        (shown.is_some(), s.sticker_picture(&hash).unwrap().read())
    };
    let there = (true, Some(sticker.webp.clone()));
    // It comes, and is on the disk as everything that comes is: the picture stays, with what
    // else is written and when nothing is.
    let change = {
        let mut s = peer.inner.lock().await;
        let mut frames = std::collections::VecDeque::from([frame]);
        let taken = crate::receive::take(&mut s, &peer.client, &mut frames).unwrap();
        taken.change.unwrap()
    };
    change.on_disk(&peer.inner).await.unwrap();
    assert_eq!(shows(&restarted(peer).await).await, there);
    // Deleted, and that is not on the disk yet.
    let change = {
        let mut s = peer.inner.lock().await;
        let id = s.history.messages(&from).last().unwrap().msg_id.clone();
        s.history.delete_message(&from, &id);
        s.change()
    };
    assert_eq!(shows(&restarted(peer).await).await, there);
    // Now it is; what nothing needs goes with the next write that takes stock.
    change.on_disk(&peer.inner).await.unwrap();
    let again = restarted(peer).await;
    assert!(!shows(&again).await.0);
    again.lock().await.persist().unwrap();
    assert_eq!(shows(&again).await, (false, None));
}

/// A sticker and a text sent right after it, while the app is busy with something else: in
/// the order they were sent.
#[tokio::test]
async fn a_text_sent_right_after_a_sticker_stays_behind_it() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let id = have(&owner.inner, 1).await.reference().hash;
    owner.asked.set_net(Net::Down);
    let busy = owner.inner.lock().await;
    let sent = {
        let sticker = send_sticker_inner(&owner.inner, pair.peer_name, None, &id, None);
        let text = async {
            tokio::task::yield_now().await; // the sticker was first
            cmd::chat::send_inner(&owner.inner, pair.peer_name.into(), "bt23".into(), None).await
        };
        let free = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(busy);
        };
        tokio::join!(sticker, text, free)
    };
    sent.0.unwrap();
    sent.1.unwrap();
    // (On this relay they may be sealed by now, and in the thread.)
    let s = owner.inner.lock().await;
    let sealed = s.history.messages(&peer).iter().map(|m| &*m.body);
    let typed = s.history.unsealed(&peer).map(|m| &*m.body);
    let sent: Vec<&str> = sealed.chain(typed).collect();
    assert_eq!(sent, [FALLBACK, "bt23"]);
}
