//! An open group says it was read each time it is drawn. And whoever wrote something hears that it
//! was read on every device, whatever becomes of the relay just then.

use std::sync::atomic::Ordering;

use client_core::history::DeliveryStatus;

use super::super::own_order_tests::{device, linked, Linked};
use super::super::queue::queue_devices_tests::{bobs_devices, has_keys, to, without_keys};
use super::super::queue::queue_tests::{came_back, on_disk, until};
use super::*;
use crate::call::group_test_mesh::{account, group};
use crate::call::test_relay::Net;
use crate::privfile::counted::writes_in;

/// What is new in it is written once, and what is not is not: the whole history goes into every
/// write, and in a busy group it is drawn several times a second.
#[tokio::test]
async fn a_group_without_anything_new_is_not_written_for() {
    let g = group(30);
    let mut s = Session {
        account: Some(account("alice")),
        data_dir: std::env::temp_dir().join(format!(
            "sona-seen-{}-{}",
            std::process::id(),
            client_core::callstate::random_call_id()
        )),
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.history.adopt_group_epoch(&g.epoch);
    let member = &s.history.group(&g.group_id).unwrap().members[0];
    let event = InboundEvent::GroupMessage {
        sender_identity_key: member.identity_key.clone(),
        group_id: g.group_id.clone(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    s.history.apply(&event);
    assert_eq!(s.history.group_unread(&g.group_id), 1);
    let dir = s.data_dir.clone();
    let inner = Arc::new(Mutex::new(s));
    for _ in 0..5 {
        mark_group_seen_inner(&inner, &g.group_id).await;
    }
    let s = inner.lock().await;
    assert_eq!(s.history.group_unread(&g.group_id), 0);
    let all = s.all_changes();
    drop(s);
    crate::cmd::queue::queue_tests::until("written", async || all.is_on_disk()).await;
    assert_eq!(writes_in(&dir), 1);
    for _ in 0..5 {
        mark_group_seen_inner(&inner, &g.group_id).await;
    }
    assert!(inner.lock().await.all_changes().is_on_disk(), "a new state");
}

/// Posts to leave without an answer for one that gets none at all: a connection that ends under it
/// is replaced once.
const UNHEARD: usize = 2;

/// Alice, and Bob on a phone and a laptop, both known to her, who wrote her `ids`. With `asked`,
/// the relay has just said whose devices there are.
async fn bob_wrote(ids: &[&str], asked: bool) -> (Linked, Account, String) {
    let t = linked();
    let (row, mut laptop) = without_keys("bob");
    has_keys(&t, &mut laptop).await;
    let mailbox = t.client.device_mailbox("bob", &row.device_id).unwrap();
    let devices = vec![device(client_core::PRIMARY_DEVICE_ID, &t.bob_key), row];
    let mut s = t.inner.lock().await;
    let pinned = devices.clone();
    s.history
        .pin_roster("bob", 0, 1, &t.bob_key, pinned)
        .unwrap();
    s.prefs.send_receipts = true;
    for id in ids {
        s.history
            .record(&t.bob_key, Direction::Incoming, id, "hey", now_secs());
    }
    s.persist().unwrap();
    drop(s);
    if asked {
        t.keep_our_route();
        bobs_devices(&t, 1, devices);
    }
    (t, laptop, mailbox)
}

/// Which of `ids` show as read on a device of Bob's that has opened what is in `mailbox`.
fn read_at(t: &Linked, by: &mut Account, mailbox: &str, ids: &[&str]) -> Vec<String> {
    let mut h = History::new();
    h.pin_contact("alice", &t.alice_key, false);
    for id in ids {
        h.record(&t.alice_key, Direction::Outgoing, id, "hey", 1);
    }
    // A post repeated because its answer was lost is the same envelope, and the relay keeps one.
    let mut kept = Vec::new();
    for envelope in t.asked.posted.lock().unwrap().iter() {
        if envelope["to"].as_str() == Some(mailbox) && !kept.contains(envelope) {
            kept.push(envelope.clone());
            let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
            match client_core::decode_frame(&frame, by) {
                client_core::Decoded::Event { event, .. } => h.apply(&event),
                other => panic!("{other:?}"),
            }
        }
    }
    let all = h.messages(&t.alice_key).iter();
    let read = all.filter(|m| m.status == DeliveryStatus::Seen);
    read.map(|m| m.msg_id.clone()).collect()
}

async fn everything_is_out(t: &Linked) {
    until("everything out", async || {
        let s = t.inner.lock().await;
        s.history.outbox_is_empty() && s.history.receipts_due().is_empty()
    })
    .await;
}

/// The relay goes away as she reads, and cannot be asked for anybody's devices. Bob's phone, his
/// laptop and her own other device hear of it when it is back: nobody is left with one tick, or a
/// badge, because a post was lost.
#[tokio::test]
async fn what_is_read_while_the_relay_is_away_shows_everywhere_when_it_is_back() {
    let (t, mut laptop, mailbox) = bob_wrote(&["m", "n"], false).await;
    t.asked.set_net(Net::Down);
    mark_seen_inner(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    assert!(t.asked.posted.lock().unwrap().is_empty());
    // (That there is something to tell is on the disk, wherever the process ends now.)
    let kept = on_disk(&t.inner).await;
    assert_eq!(kept.unread_count(&t.bob_key), 0);
    let told = kept.receipts_due().len() + kept.outbox_len();
    assert_eq!(told, 3, "one for each device");
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    let phone = identity_hash_for("bob");
    for at in [&phone, &mailbox, &t.linked_mailbox] {
        until("told", async || to(&t.asked, at).len() == 1).await;
    }
    everything_is_out(&t).await;
    assert_eq!(read_at(&t, &mut laptop, &mailbox, &["m", "n"]), ["m", "n"]);
}

/// The process ends while the receipts are being posted: the next one posts them. Those that got in
/// are not told of again once anything was written since.
#[tokio::test]
async fn a_receipt_whose_post_the_process_did_not_live_to_see_the_end_of_goes_again() {
    let (t, mut laptop, mailbox) = bob_wrote(&["m"], true).await;
    t.asked.hold_posts();
    mark_seen_first(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    until("being posted", async || {
        t.asked.holding.load(Ordering::SeqCst) == 3
    })
    .await;
    t.asked.drop_posts(3 * UNHEARD);
    t.asked.let_posts_in();
    {
        let mut s = t.inner.lock().await;
        s.history = s.read_history(s.account.as_ref().unwrap());
        assert_eq!(s.history.outbox_len(), 3, "one for each device");
    }
    came_back(&t.inner).await;
    for at in [&identity_hash_for("bob"), &mailbox, &t.linked_mailbox] {
        until("told", async || !to(&t.asked, at).is_empty()).await;
    }
    everything_is_out(&t).await;
    assert_eq!(read_at(&t, &mut laptop, &mailbox, &["m"]), ["m"]);
    let mut s = t.inner.lock().await;
    s.persist().unwrap();
    s.history = s.read_history(s.account.as_ref().unwrap());
    assert!(s.history.outbox_is_empty() && s.history.receipts_due().is_empty());
}

/// That something came in is told by one post, and whether that got there is not known: it is made
/// again, with the same envelope, so that the first copy cannot come after what was sealed later.
#[tokio::test]
async fn a_delivered_receipt_with_no_answer_goes_again_as_it_is() {
    let (t, _, _) = bob_wrote(&[], true).await;
    t.asked.mute_posts(UNHEARD);
    let placed = {
        let mut s = t.inner.lock().await;
        let sess = &mut *s;
        let account = sess.account.as_mut().unwrap();
        let ids = vec!["m".to_string()];
        let placed = t
            .client
            .place_delivered(account, &mut sess.history, "bob", &t.bob_key, ids);
        sess.persist().unwrap();
        placed.unwrap()
    };
    post(&t.inner, &t.client, placed).await;
    until("told", async || {
        to(&t.asked, &identity_hash_for("bob")).len() == UNHEARD + 1
    })
    .await;
    everything_is_out(&t).await;
    let posted = t.asked.posted.lock().unwrap();
    assert!(posted.iter().all(|e| e == &posted[0]));
}
