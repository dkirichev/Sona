//! Notes to self reach the account's other devices whenever they can, in the order things
//! happened, and wait for nobody in an account that has no others.

use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::OWED_AT_ONCE;

use super::*;
use crate::call::test_relay::Net;
use crate::cmd::own_order_tests::{linked, Linked};
use crate::cmd::queue::queue_devices_tests::{has_keys, keep_ours, to, without_keys};
use crate::cmd::queue::queue_stickers_tests::have;
use crate::cmd::queue::queue_tests::{came_back, until};

const NOTES: &str = NOTE_TO_SELF_PEER;

/// The history of one of our other devices, `me`.
fn elsewhere(t: &Linked, me: &RosterDevice, seq: u64, devices: Vec<RosterDevice>) -> History {
    let mut h = History::new();
    h.set_self_device(&me.device_id, false);
    h.set_self_primary_key(&t.alice_key);
    h.pin_roster("alice", 0, seq, &t.alice_key, devices)
        .unwrap();
    h
}

/// What reached `mailbox` from the `from`th on, taken in there.
pub(in crate::cmd) fn reads(
    t: &Linked,
    mailbox: &str,
    from: usize,
    account: &mut Account,
    history: &mut History,
) {
    let posted = t.asked.posted.lock().unwrap().clone();
    let its = posted.iter().filter(|e| e["to"].as_str() == Some(mailbox));
    for envelope in its.skip(from) {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, account) {
            client_core::Decoded::Event { event, .. } => history.apply(&event),
            other => panic!("{other:?}"),
        }
    }
}

/// The notes a device shows: what each says, whether it was edited, and its timer.
type Shown = (Vec<(String, bool, bool)>, Option<u64>);

fn shows(h: &History) -> Shown {
    let notes = h.messages(NOTES).iter().filter(|m| !m.system);
    let notes = notes.map(|m| (m.text().to_string(), m.edited, m.forwarded));
    (notes.collect(), h.timer(NOTES))
}

fn ids_here(h: &History) -> Vec<String> {
    let notes = h.messages(NOTES).iter().filter(|m| !m.system);
    notes.map(|m| m.msg_id.clone()).collect()
}

/// The process ends and starts again: what it knows is what is on the disk.
async fn restart(t: &Linked) {
    let mut s = t.inner.lock().await;
    s.history = s.read_history(s.account.as_ref().unwrap());
}

pub(in crate::cmd) async fn nothing_to_tell(t: &Linked) -> bool {
    t.inner.lock().await.history.note_news().is_empty()
}

/// Text, a sticker, a file, one forwarded; edited, deleted; the timer set, all with no network:
/// it is here at once, as sent, and stays over a restart. Once the network is back our other
/// device shows the same.
#[tokio::test]
async fn notes_written_with_no_network_reach_our_other_device() {
    let t = linked();
    t.asked.set_net(Net::Down);
    for text in ["one", "two", "three"] {
        send_note_inner(&t.inner, text, None).await.unwrap();
    }
    let here = ids_here(&t.inner.lock().await.history);
    cmd::chat::edit_inner(&t.inner, NOTES, NOTES, &here[0], "one, edited")
        .await
        .unwrap();
    cmd::chat::delete_everyone_inner(&t.inner, NOTES, NOTES, &here[1])
        .await
        .unwrap();
    let sticker = have(&t.inner, 1).await;
    cmd::stickers::send_sticker_inner(&t.inner, NOTES, None, &sticker.reference().hash, None)
        .await
        .unwrap();
    set_timer(&t.inner, Some(3600)).await.unwrap();
    let file = AttachmentRef {
        blob_id: "blob".into(),
        key: "key".into(),
        filename: "plan.pdf".into(),
        size: 1,
        content_hash: "hash".into(),
        ts: now_secs(),
        voice: false,
        duration_secs: 0,
        caption: None,
        peaks: Vec::new(),
        px: None,
        reply: None,
    };
    write(
        &mut *t.inner.lock().await,
        What::File(file),
        Some(here[2].clone()),
        true,
    )
    .unwrap();
    tell(&t.inner);
    let want: Shown = (
        vec![
            ("one, edited".into(), true, false),
            ("three".into(), false, false),
            ("Sticker".into(), false, false),
            ("plan.pdf".into(), false, true),
        ],
        Some(3600),
    );
    assert_eq!(shows(&t.inner.lock().await.history), want);
    restart(&t).await;
    assert_eq!(shows(&t.inner.lock().await.history), want);
    assert!(t.asked.posted.lock().unwrap().is_empty());

    t.keep_our_route();
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    until("told", async || {
        nothing_to_tell(&t).await && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
    let mut there = elsewhere(&t, &t.devices[1], 1, t.devices.clone());
    let mut account = t.linked.lock().await;
    reads(&t, &t.linked_mailbox, 0, &mut account, &mut there);
    assert_eq!(shows(&there), want);
    let s = t.inner.lock().await;
    // The file answers "three", there as here.
    for history in [&there, &s.history] {
        let file = history.messages(NOTES).iter().rfind(|m| !m.system).unwrap();
        assert_eq!(file.answers().map(|r| &r.msg_id), Some(&here[2]));
    }
    assert_eq!(ids_here(&there), ids_here(&s.history));
    for (a, b) in there
        .messages(NOTES)
        .iter()
        .zip(s.history.messages(NOTES).iter().filter(|m| !m.system))
    {
        assert_eq!((a.delete_at, a.sent_at), (b.delete_at, b.sent_at));
    }
}

/// With the network there it goes at once; and a note that is edited or deleted later is there.
#[tokio::test]
async fn what_is_done_to_a_note_is_done_on_our_other_device() {
    let t = linked();
    t.keep_our_route();
    let mut there = elsewhere(&t, &t.devices[1], 1, t.devices.clone());
    let mut account = t.linked.lock().await;
    let mut read = 0;
    let mut arrives = async |n: usize| {
        t.keep_our_route();
        until("its copy", async || {
            to(&t.asked, &t.linked_mailbox).len() == read + n
        })
        .await;
        reads(&t, &t.linked_mailbox, read, &mut account, &mut there);
        read += n;
        shows(&there).0
    };
    let is = |text: &str, edited: bool| vec![(text.to_string(), edited, false)];
    send_note_inner(&t.inner, "teh", None).await.unwrap();
    assert_eq!(arrives(1).await, is("teh", false));
    let id = ids_here(&t.inner.lock().await.history).remove(0);
    t.keep_our_route();
    cmd::chat::edit_inner(&t.inner, NOTES, NOTES, &id, "the")
        .await
        .unwrap();
    assert_eq!(arrives(1).await, is("the", true));
    t.keep_our_route();
    cmd::chat::delete_everyone_inner(&t.inner, NOTES, NOTES, &id)
        .await
        .unwrap();
    assert_eq!(arrives(1).await, []);
}

/// One of our devices has no keys yet. The other is told at once; this one, when it has some:
/// everything, in order, and no more at a time than a device should have to wait for.
#[tokio::test]
async fn a_device_without_keys_is_told_of_the_notes_later() {
    let t = linked();
    let (row, mut tablet) = without_keys("alice");
    let tablets = t.client.device_mailbox("alice", &row.device_id).unwrap();
    let mut devices = t.devices.clone();
    devices.push(row.clone());
    let keep = || keep_ours(&t, 2, devices.clone());
    let n = OWED_AT_ONCE + 6;
    for i in 0..n {
        keep();
        send_note_inner(&t.inner, &format!("n{i}"), None)
            .await
            .unwrap();
    }
    until("our laptop's", async || {
        keep();
        to(&t.asked, &t.linked_mailbox).len() == n
    })
    .await;
    let first = ids_here(&t.inner.lock().await.history).remove(0);
    keep();
    cmd::chat::delete_everyone_inner(&t.inner, NOTES, NOTES, &first)
        .await
        .unwrap();
    restart(&t).await;
    let key = tablet.ratchet_ref().identity_key();
    assert!(t.inner.lock().await.history.owes(&key));
    assert!(to(&t.asked, &tablets).is_empty());

    has_keys(&t, &mut tablet).await;
    t.asked.hold_posts();
    keep();
    let owed = cmd::owed::heard_from(&mut *t.inner.lock().await, &key);
    assert_eq!(owed, [(NOTES.to_string(), false)]);
    tell(&t.inner);
    until("sealed", async || {
        t.inner.lock().await.history.outbox_for(&tablets).len() == OWED_AT_ONCE
    })
    .await;
    t.asked.let_posts_in();
    until("all of it", async || {
        keep();
        nothing_to_tell(&t).await && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
    let mut there = elsewhere(&t, &row, 2, devices.clone());
    reads(&t, &tablets, 0, &mut tablet, &mut there);
    let here = shows(&t.inner.lock().await.history);
    assert_eq!(here.0.len(), n - 1);
    assert_eq!(shows(&there), here);
    assert!(!t.inner.lock().await.history.owes(&key));
}

/// Nobody to tell: an account with one device, and a relay that does not know of devices. Nothing
/// is sealed, and nothing waits for ever.
#[tokio::test]
async fn an_account_without_other_devices_has_nobody_to_tell() {
    for multi in [true, false] {
        let t = linked();
        if !multi {
            let mut s = t.inner.lock().await;
            s.multi_device = false;
            s.prefs.relay_multi_device = Some(false);
        }
        t.asked.set_net(Net::Down);
        send_note_inner(&t.inner, "a note", None).await.unwrap();
        set_timer(&t.inner, Some(60)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        if multi {
            assert!(!nothing_to_tell(&t).await, "nobody could be asked");
        }
        let alone = vec![t.devices[0].clone()];
        // (No older than what was known: the laptop was taken off the account.)
        keep_ours(&t, 2, alone);
        t.asked.set_net(Net::Up);
        came_back(&t.inner).await;
        until("the list empties, on the disk too", async || {
            let s = t.inner.lock().await;
            let on_disk = s.read_history(s.account.as_ref().unwrap());
            s.history.note_news().is_empty() && on_disk.note_news().is_empty()
        })
        .await;
        let s = t.inner.lock().await;
        assert!(s.history.outbox_is_empty());
        assert_eq!(shows(&s.history).0.len(), 1);
        drop(s);
        assert!(t.asked.posted.lock().unwrap().is_empty());
    }
}

/// A device that takes the history over is told nothing twice: what this one still has to tell
/// is this one's to tell.
#[tokio::test]
async fn what_is_still_to_be_told_stays_on_this_device() {
    let t = linked();
    t.asked.set_net(Net::Down);
    send_note_inner(&t.inner, "a note", None).await.unwrap();
    let s = t.inner.lock().await;
    let there = History::import_plaintext(&s.history.export_plaintext()).unwrap();
    assert!(there.note_news().is_empty());
    assert_eq!(there.messages(NOTES).len(), 1);
}
