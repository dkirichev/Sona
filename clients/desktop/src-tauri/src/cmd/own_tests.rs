//! What the user sets, deletes and reads here is so on their other devices, and what they did there
//! is followed here.

use super::*;
use crate::call::group_test_mesh::{account, Asked};
use crate::call::test_relay::Net;
use crate::cmd::notes::notes_tests::{nothing_to_tell, reads};
use crate::cmd::own_order_tests::{linked, Linked};
use crate::cmd::queue::queue_tests::{came_back, until};

/// Our other device, with the same contact and group; and this one knows that it is there.
async fn other(t: &Linked) -> History {
    let mut s = t.inner.lock().await;
    s.history.set_self_primary_key(&t.alice_key);
    assert!(s.history.has_other_devices());
    let mut there = s.history.clone();
    there.set_self_device(&t.devices[1].device_id, false);
    there.set_self_primary_key(&t.alice_key);
    there
}

/// Everything there is to tell has gone.
async fn told(t: &Linked) {
    until("told", async || {
        nothing_to_tell(t).await && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
}

/// What was posted to our other device after the first `from`, taken in there.
async fn arrived(t: &Linked, from: usize, there: &mut History) {
    let mut account = t.linked.lock().await;
    reads(t, &t.linked_mailbox, from, &mut account, there);
}

fn posted_to(asked: &Asked, mailbox: &str) -> usize {
    let posted = asked.posted.lock().unwrap();
    let its = posted.iter().filter(|e| e["to"].as_str() == Some(mailbox));
    its.count()
}

async fn has_from_bob(t: &Linked, id: &str) {
    let mut s = t.inner.lock().await;
    s.history.record_full(
        &t.bob_key,
        Direction::Incoming,
        id,
        id,
        now_secs(),
        None,
        None,
    );
}

/// Set with no network and written down; the process ends; with the network back our other device
/// has all of it: a chat's, a group's, and what is the person's.
#[tokio::test]
async fn what_is_set_here_with_no_network_is_set_on_our_other_device() {
    let t = linked();
    let mut there = other(&t).await;
    t.asked.set_net(Net::Down);
    {
        let mut s = t.inner.lock().await;
        s.history.set_for_contact("bob", |c| {
            c.nickname = Some("Bobby".into());
            c.pinned = true;
        });
        s.history.set_group_muted(&t.group_id, Some(u64::MAX));
        shows(&t.inner, &mut s, Some(false), None).unwrap();
        s.history = s.read_history(s.account.as_ref().unwrap());
    }
    t.keep_our_route();
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    told(&t).await;
    arrived(&t, 0, &mut there).await;
    let s = t.inner.lock().await;
    let pin = |h: &History| {
        let pin = h.contact_pins().find(|(name, _)| *name == "bob");
        pin.map(|(_, p)| (p.nickname.clone(), p.pinned))
    };
    assert_eq!(pin(&there), Some((Some("Bobby".into()), true)));
    assert_eq!(pin(&there), pin(&s.history));
    let muted = there.group(&t.group_id).unwrap().muted_until;
    assert_eq!(muted, Some(u64::MAX));
    assert_eq!(there.person_shows(), (Some(false), None));
}

/// A message deleted for ourselves, one of Bob's and one of the group's, and then the whole chat:
/// gone there too.
#[tokio::test]
async fn what_is_deleted_here_for_me_is_deleted_on_our_other_device() {
    let t = linked();
    let mut there = other(&t).await;
    t.keep_our_route();
    has_from_bob(&t, "a").await;
    has_from_bob(&t, "b").await;
    for id in ["a", "b"] {
        let at = now_secs();
        there.record_full(&t.bob_key, Direction::Incoming, id, id, at, None, None);
    }
    {
        let mut s = t.inner.lock().await;
        delete_message(&mut s, &t.bob_key, "a");
        save_and_tell(&t.inner, &mut s).unwrap();
        assert!(s.history.message(&t.bob_key, "a").is_none());
    }
    told(&t).await;
    arrived(&t, 0, &mut there).await;
    let left = |h: &History| h.messages(&t.bob_key).len();
    assert_eq!(left(&there), 1);
    let so_far = posted_to(&t.asked, &t.linked_mailbox);
    cmd::contacts::delete_chat_inner(&t.inner, "bob", &t.bob_key, false)
        .await
        .unwrap();
    told(&t).await;
    arrived(&t, so_far, &mut there).await;
    assert_eq!(left(&there), 0);
    assert_eq!(there.pinned_contact_key("bob"), None);
}

/// With read receipts off Bob is told nothing, and our other device is.
#[tokio::test]
async fn with_receipts_off_our_other_device_still_hears_what_was_read() {
    let t = linked();
    let mut there = other(&t).await;
    has_from_bob(&t, "a").await;
    there.record_full(&t.bob_key, Direction::Incoming, "a", "a", 1, None, None);
    t.keep_routes();
    t.inner.lock().await.prefs.send_receipts = false;
    cmd::chat::mark_seen_inner(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    until("posted", async || {
        posted_to(&t.asked, &t.linked_mailbox) == 1
    })
    .await;
    arrived(&t, 0, &mut there).await;
    assert_eq!(there.unread_count(&t.bob_key), 0);
    assert_eq!(t.asked.posted.lock().unwrap().len(), 1, "and nobody else");
}

/// What was read in a group here is read there, though no member hears of it.
#[tokio::test]
async fn a_group_read_here_is_read_on_our_other_device() {
    let t = linked();
    let mut there = other(&t).await;
    let said = InboundEvent::GroupMessage {
        sender_identity_key: t.bob_key.clone(),
        group_id: t.group_id.clone(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        sticker: None,
        epoch: None,
    };
    t.inner.lock().await.history.apply(&said);
    there.apply(&said);
    assert_eq!(there.group_unread(&t.group_id), 1);
    cmd::receipts::mark_group_seen_inner(&t.inner, &t.group_id).await;
    until("posted", async || {
        posted_to(&t.asked, &t.linked_mailbox) == 1
    })
    .await;
    arrived(&t, 0, &mut there).await;
    assert_eq!(there.group_unread(&t.group_id), 0);
    assert_eq!(t.asked.posted.lock().unwrap().len(), 1);
}

/// Whoever writes in a group has read what is there: on our other device too, where what was written
/// is not new either.
#[tokio::test]
async fn a_group_written_in_here_is_read_on_our_other_device() {
    let t = linked();
    t.keep_routes();
    let mut there = other(&t).await;
    let said = InboundEvent::GroupMessage {
        sender_identity_key: t.bob_key.clone(),
        group_id: t.group_id.clone(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        sticker: None,
        epoch: None,
    };
    t.inner.lock().await.history.apply(&said);
    there.apply(&said);
    let group = t.group_id.clone();
    let m = cmd::groups::send_group_inner(&t.inner, group.clone(), "hello".into(), None).await;
    let m = m.unwrap().msg_id;
    until("posted", async || {
        posted_to(&t.asked, &t.linked_mailbox) == 2
    })
    .await;
    arrived(&t, 0, &mut there).await;
    assert_eq!(there.group_message(&group, &m).unwrap().body, "hello");
    assert_eq!(there.group_unread(&group), 0);
}

/// `set` as our linked device tells of it.
fn heard(t: &Linked, set: OwnSetting) -> InboundEvent {
    InboundEvent::SelfNews {
        sender_identity_key: t.devices[1].identity_key.clone(),
        news: client_core::history::OwnNews {
            set: vec![client_core::history::SetAt {
                set,
                at: 5,
                by: t.devices[1].device_id.clone(),
            }],
            ..Default::default()
        },
    }
}

/// Bob is blocked on our other device: what waits here to go to him does not go. And whether
/// receipts are sent is what was set there.
#[tokio::test]
async fn what_was_set_on_our_other_device_is_followed_here() {
    let t = linked();
    let _ = other(&t).await;
    t.asked.set_net(Net::Down);
    let sent = cmd::chat::send_inner(&t.inner, "bob".into(), "wait".into(), None);
    let sent = sent.await.unwrap();
    let mut s = t.inner.lock().await;
    s.history.apply(&heard(
        &t,
        OwnSetting::Blocked {
            of: t.bob_key.clone(),
            on: true,
            name: Some("bob".into()),
        },
    ));
    s.history
        .apply(&heard(&t, OwnSetting::Receipts { on: false }));
    assert!(s.prefs.send_receipts);
    follow(&t.inner, &mut s, true);
    let waits = s.history.unsent_by_id(&sent.msg_id).unwrap();
    assert!(waits.failed.is_some(), "it went on waiting");
    assert!(!s.prefs.send_receipts);
}

/// The same when it was only just found out that the device is ours, and what it said had waited for
/// that.
#[tokio::test]
async fn what_waited_for_whose_it_is_is_followed_as_well() {
    let t = linked();
    let _ = other(&t).await;
    let client = {
        let mut s = t.inner.lock().await;
        s.history
            .apply(&heard(&t, OwnSetting::Receipts { on: false }));
        s.client.clone().unwrap()
    };
    let replay = crate::attr_heal::Replay {
        plans: Vec::new(),
        call_signals: Vec::new(),
        applied: true,
    };
    crate::attr_heal::finish_replay(&t.inner, &client, replay).await;
    assert!(!t.inner.lock().await.prefs.send_receipts);
}

/// A device that begins, or was away, asks what is set: it is told without waiting for anything else.
#[tokio::test]
async fn who_asks_is_told_at_once() {
    let t = linked();
    t.keep_our_route();
    let mut there = other(&t).await;
    {
        let mut s = t.inner.lock().await;
        let set = s.history.set_for_contact("bob", |c| c.pinned = true);
        assert!(set && s.history.note_news().len() == 1);
        save_and_tell(&t.inner, &mut s).unwrap();
    }
    told(&t).await;
    let before = posted_to(&t.asked, &t.linked_mailbox);
    {
        let mut s = t.inner.lock().await;
        s.history.apply(&InboundEvent::SelfNews {
            sender_identity_key: t.devices[1].identity_key.clone(),
            news: client_core::history::OwnNews {
                ask: true,
                ..Default::default()
            },
        });
        follow(&t.inner, &mut s, true);
    }
    until("answered", async || {
        posted_to(&t.asked, &t.linked_mailbox) > before
    })
    .await;
    arrived(&t, 0, &mut there).await;
    assert!(there
        .contact_pins()
        .any(|(name, c)| name == "bob" && c.pinned));
}

/// The first connection with another device beside this one: it says what was set here before, and
/// asks. Once.
#[tokio::test]
async fn a_device_begins_once() {
    let t = linked();
    t.keep_our_route();
    let mut there = other(&t).await;
    let mut account = t.linked.lock().await;
    {
        let mut s = t.inner.lock().await;
        s.prefs.send_typing = false;
        s.history
            .with_contact_mut("bob", |c| c.nickname = Some("Bobby".into()));
        begin(&t.inner, &mut s, 0);
        begin(&t.inner, &mut s, 0);
        assert_eq!(s.history.note_news().len(), 1);
        s.persist().unwrap();
    }
    told(&t).await;
    reads(&t, &t.linked_mailbox, 0, &mut account, &mut there);
    assert_eq!(there.person_shows(), (None, Some(false)));
    // It was asked, and has nothing that is not known here.
    assert!(there.note_news().iter().all(|n| n.only.is_some()));
    begin(&t.inner, &mut *t.inner.lock().await, 0);
    assert!(nothing_to_tell(&t).await);

    // Off for longer than anything waits for it, it asks again; and not each time from then on.
    let mut s = t.inner.lock().await;
    s.history.back_again(0, now_secs() - 40 * 24 * 3600);
    follow(&t.inner, &mut s, false); // (what waited comes in)
    for _ in 0..2 {
        begin(&t.inner, &mut s, 0);
        assert_eq!(s.history.note_news().len(), 1);
        assert!(s.history.note_news()[0].ask);
    }
}

/// Whoever gets our messages says so to the device that sent them: that one tells our other
/// device, of all that came in at once.
#[tokio::test]
async fn what_arrived_is_shown_on_our_other_device() {
    let t = linked();
    let mut there = other(&t).await;
    let mut carl = account("carl");
    let carl_key = carl.ratchet_ref().identity_key();
    let mut s = t.inner.lock().await;
    let bundle = s.account.as_mut().unwrap().ratchet().create_bundle();
    carl.ratchet().establish_outbound(&bundle).unwrap();
    for h in [&mut s.history, &mut there] {
        h.pin_contact("carl", &carl_key, true);
        for id in ["a", "b", "c"] {
            h.record(&carl_key, Direction::Outgoing, id, id, now_secs());
        }
    }
    let mut frames = std::collections::VecDeque::new();
    for ids in [["a"], ["b"]] {
        // (His own history each time, or the second waits for the first.)
        let (mut his, ids) = (History::new(), ids.map(str::to_string).into());
        let said = t
            .client
            .place_delivered(&mut carl, &mut his, "alice", &t.alice_key, ids);
        t.client.post_placed(said.unwrap()).await.unwrap();
        let said = t.asked.posted.lock().unwrap().pop().unwrap();
        frames.push_back(serde_json::json!({ "type": "message", "envelope": said }).to_string());
    }
    let taken = crate::receive::take(&mut s, &t.client, &mut frames).unwrap();
    drop(s);
    assert_eq!(taken.acks.len(), 2);
    for placed in taken.receipts {
        t.client.post_placed(placed).await.unwrap();
    }
    assert_eq!(posted_to(&t.asked, &t.linked_mailbox), 1);
    arrived(&t, 0, &mut there).await;
    let s = t.inner.lock().await;
    for h in [&s.history, &there] {
        let status = |id: &str| h.message(&carl_key, id).unwrap().status;
        let shown = ["a", "b", "c"].map(status);
        use DeliveryStatus::{Delivered, Sent};
        assert_eq!(shown, [Delivered, Delivered, Sent]);
    }
}
