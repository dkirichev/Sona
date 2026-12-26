//! What waits to be posted: nothing of it is dropped, however much there is to send; what holds
//! the outbox in bounds is that no more is sealed. And a contact who is blocked gets no more of
//! it.

use std::collections::HashSet;

use client_core::history::{Change, OUTBOX_FULL};
use client_core::multidevice::OWED_AT_ONCE;

use super::own_order_tests::{device, linked, Linked};
use super::queue::queue_devices_tests::{bobs_devices, has_keys, to, without_keys};
use super::queue::queue_tests::{came_back, out, send, until};
use crate::call::group_test_mesh::Asked;
use crate::call::test_relay::Net;
use crate::*;

/// Carol, a contact of alice's, who writes to her.
struct Carol {
    account: Account,
    key: String,
}

async fn carol(t: &Linked) -> Carol {
    let mut account = crate::call::group_test_mesh::account("carol");
    let key = account.ratchet_ref().identity_key();
    let mut s = t.inner.lock().await;
    s.history.pin_contact("carol", &key, true);
    let bundle = s.account.as_mut().unwrap().ratchet().create_bundle();
    account.ratchet().establish_outbound(&bundle).unwrap();
    Carol { account, key }
}

impl Carol {
    /// A message to alice, as a delivery frame.
    fn says(&mut self, t: &Linked, text: &str) -> String {
        let to = contact_for("alice", &t.alice_key);
        let sealed = t
            .client
            .prepare_message(&mut self.account, &to, text)
            .unwrap();
        serde_json::json!({ "type": "message", "envelope": sealed.envelope }).to_string()
    }
}

/// What came in at once is taken as the delivery loop does.
async fn take(t: &Linked, frames: Vec<String>) {
    let mut frames = frames.into();
    let taken = crate::receive::take(&mut *t.inner.lock().await, &t.client, &mut frames).unwrap();
    assert!(frames.is_empty() && !taken.undecryptable);
    if let Some(change) = taken.change {
        change.on_disk(&t.inner).await.unwrap();
    }
    for placed in taken.receipts {
        let client = t.client.clone();
        eng().spawn(async move { client.post_placed(placed).await });
    }
    if taken.queued {
        spawn_outbox_drain(t.inner.clone(), t.client.clone(), 0);
    }
}

fn bodies(asked: &Asked, to: &str, by: &mut Account) -> Vec<Said> {
    events(asked, to, by).into_iter().map(said).collect()
}

/// What reached the mailbox `to`, opened by its device. (A post that gets no answer in time goes
/// once more, with the same bytes: the relay keeps one of the two.)
fn events(asked: &Asked, to: &str, by: &mut Account) -> Vec<InboundEvent> {
    let posted = asked.posted.lock().unwrap().clone();
    let its = posted.iter().filter(|e| e["to"].as_str() == Some(to));
    let mut kept = HashSet::new();
    let its = its.filter(|e| kept.insert(e.to_string()));
    its.map(|envelope| {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, by) {
            client_core::Decoded::Event { event, .. } => event,
            other => panic!("{other:?}"),
        }
    })
    .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Said {
    Text(String),
    Ticks(Vec<String>),
    Deleted(String),
    Other(String),
}

fn said(event: InboundEvent) -> Said {
    match event {
        InboundEvent::Message { body, .. }
        | InboundEvent::SelfSentText { body, .. }
        | InboundEvent::ForwardedIncoming { body, .. }
        | InboundEvent::GroupMessage { body, .. } => Said::Text(body),
        InboundEvent::Receipt { ids, .. } | InboundEvent::SelfReadSeen { ids, .. } => {
            Said::Ticks(ids)
        }
        InboundEvent::MessageDeleted { msg_id, .. } => Said::Deleted(msg_id),
        InboundEvent::SelfChanged { change, .. } => Said::Deleted(change.msg_id.unwrap()),
        other => Said::Other(format!("{other:?}")),
    }
}

/// The history of alice's laptop, with nobody in it yet.
fn laptops_history(t: &Linked) -> History {
    let mut laptop = History::new();
    laptop.set_self_device(&t.devices[1].device_id, false);
    laptop.set_self_primary_key(&t.alice_key);
    laptop
        .pin_roster("alice", 0, 1, &t.alice_key, t.devices.clone())
        .unwrap();
    laptop
}

/// Our primary device was off for a day. What comes in then it passes on to the laptop, all of
/// it: here the relay answers nothing for a while, and there is more than the outbox should hold.
/// Every message has its tick in the end too, in far fewer receipts.
#[tokio::test]
async fn a_night_of_messages_is_passed_on_whole() {
    let t = linked();
    let mut carol = carol(&t).await;
    t.asked.hold_posts();
    let n = OUTBOX_FULL + 250;
    let texts: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
    for some in texts.chunks(20) {
        let frames = some.iter().map(|text| carol.says(&t, text)).collect();
        take(&t, frames).await;
        let s = t.inner.lock().await;
        assert!(s.history.outbox_len() <= OWED_AT_ONCE + 3);
        assert!(s.history.receipts_due().is_empty());
    }
    let ids: Vec<String> = {
        let mut s = t.inner.lock().await;
        // (And over a restart.)
        s.history = s.read_history(s.account.as_ref().unwrap());
        let all = s.history.messages(&carol.key).iter();
        all.map(|m| m.msg_id.clone()).collect()
    };
    assert_eq!(ids.len(), n);
    t.asked.let_posts_in();
    came_back(&t.inner).await;
    let carols = identity_hash_for("carol");
    until("everything", async || {
        to(&t.asked, &t.linked_mailbox).len() >= n && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
    // The laptop knows carol, and shows what her messages say under her, each once, in order.
    let mut laptop = laptops_history(&t);
    laptop.pin_contact("carol", &carol.key, true);
    let passed_on = events(&t.asked, &t.linked_mailbox, &mut *t.linked.lock().await);
    assert_eq!(passed_on.len(), n);
    passed_on.iter().for_each(|event| laptop.apply(event));
    let shown = laptop.messages(&carol.key).iter();
    let shown: Vec<&str> = shown.map(|m| m.body.as_str()).collect();
    assert_eq!(shown, texts);
    let ticks = bodies(&t.asked, &carols, &mut carol.account);
    assert!(ticks.len() < 10, "{}", ticks.len());
    let ticked: HashSet<String> = ticks
        .into_iter()
        .flat_map(|said| match said {
            Said::Ticks(ids) => ids,
            other => panic!("{other:?}"),
        })
        .collect();
    let missed = ids.iter().filter(|id| !ticked.contains(*id)).count();
    assert_eq!(missed, 0, "without a tick");
}

/// The same from somebody who is no contact yet: the laptop has their request, under the name and
/// the key they have, with everything they wrote in it. They get no tick.
#[tokio::test]
async fn a_request_is_passed_on_whole_and_under_its_name() {
    let t = linked();
    let mut carol = carol(&t).await;
    t.inner.lock().await.history.remove_contact("carol");
    t.asked.hold_posts();
    let n = OWED_AT_ONCE + 16;
    let texts: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
    for some in texts.chunks(20) {
        let frames = some.iter().map(|text| carol.says(&t, text)).collect();
        take(&t, frames).await;
    }
    {
        let s = t.inner.lock().await;
        assert!(s.history.request_pending_for_key(&carol.key));
        assert_eq!(s.history.messages(&carol.key).len(), n);
        assert_eq!(s.history.outbox_len(), OWED_AT_ONCE);
    }
    t.asked.let_posts_in();
    came_back(&t.inner).await;
    until("everything", async || {
        to(&t.asked, &t.linked_mailbox).len() >= n && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
    let mut laptop = laptops_history(&t);
    let passed_on = events(&t.asked, &t.linked_mailbox, &mut *t.linked.lock().await);
    for event in &passed_on {
        // Each says whose it is: the laptop may have none of those before it.
        let InboundEvent::ForwardedIncoming {
            from_key,
            from_username,
            ..
        } = event
        else {
            panic!("{event:?}");
        };
        assert_eq!((from_username.as_str(), from_key), ("carol", &carol.key));
        laptop.apply(event);
    }
    let requests = laptop.pending_requests();
    let requests: Vec<(String, &str)> = requests
        .iter()
        .map(|(key, pin)| (History::display_name(key, pin), pin.identity_key.as_str()))
        .collect();
    assert_eq!(requests, [("carol".to_string(), carol.key.as_str())]);
    let shown = laptop.messages(&carol.key).iter();
    let shown: Vec<&str> = shown.map(|m| m.body.as_str()).collect();
    assert_eq!(shown, texts);
    assert!(to(&t.asked, &identity_hash_for("carol")).is_empty());
}

/// Deleted with no network, one after the other: the outbox takes what it should hold, and every
/// deletion gets there.
#[tokio::test]
async fn more_deletions_than_the_outbox_holds_all_arrive() {
    let t = linked();
    let mut carol = carol(&t).await;
    {
        // (The session is hers: she has written.)
        let hi = carol.says(&t, "hi");
        take(&t, vec![hi]).await;
    }
    t.asked.set_net(Net::Down);
    let ids: Vec<String> = (0..OUTBOX_FULL).map(|i| format!("m{i}")).collect();
    {
        let mut s = t.inner.lock().await;
        let at = now_secs();
        for id in &ids {
            let out = Direction::Outgoing;
            s.history.record(&carol.key, out, id, id, at);
        }
        for id in &ids {
            let deleted = Change::delete(id);
            cmd::changes::say(&mut s, "carol", &carol.key, deleted).unwrap();
            s.history.delete_message_for_everyone(&carol.key, id);
        }
        assert!(s.history.outbox_len() <= 2 * 64 + 2);
        assert_eq!(s.history.pending_changes().len(), ids.len());
        s.persist().unwrap();
    }
    let alone = |t: &Linked| {
        t.keep_our_route();
        let carol = client_core::multidevice::ResolvedDevices {
            primary_key: carol.key.clone(),
            roster_seq: None,
            devices: vec![device(client_core::PRIMARY_DEVICE_ID, &carol.key)],
            proven: Vec::new(),
        };
        let update = client_core::multidevice::RosterUpdate::Absent {
            primary_key: carol.primary_key.clone(),
            binding_seq: 0,
        };
        t.client.keep_resolve_for_tests("carol", (carol, update));
    };
    alone(&t);
    t.asked.set_net(Net::Up);
    came_back(&t.inner).await;
    until("everything", async || {
        alone(&t);
        let s = t.inner.lock().await;
        s.history.pending_changes().is_empty() && s.history.outbox_is_empty()
    })
    .await;
    let gone = |said: Vec<Said>| -> Vec<String> {
        let ids = said.into_iter().filter_map(|said| match said {
            Said::Deleted(id) => Some(id),
            _ => None,
        });
        ids.collect()
    };
    let hers = bodies(&t.asked, &identity_hash_for("carol"), &mut carol.account);
    assert_eq!(gone(hers), ids);
    let ours = bodies(&t.asked, &t.linked_mailbox, &mut *t.linked.lock().await);
    assert_eq!(gone(ours), ids);
}

/// Blocked while things wait for his devices: a message one of them was owed, an edit, a tick, a
/// typed message. None of it goes; what is for the group does, and what is for our own laptop.
/// When he is no longer blocked, his devices get the message and the edit by themselves.
#[tokio::test]
async fn nothing_more_goes_to_a_contact_who_is_blocked() {
    let t = linked();
    let (row, mut laptop) = without_keys("bob");
    let mailbox = t.client.device_mailbox("bob", &row.device_id).unwrap();
    let bob = identity_hash_for("bob");
    let devices = vec![device(client_core::PRIMARY_DEVICE_ID, &t.bob_key), row];
    let keep = || {
        t.keep_our_route();
        bobs_devices(&t, 1, devices.clone());
    };
    keep();
    let one = send(&t.inner, "bob", "one").await;
    out(&t.inner, &one.msg_id).await;
    until("our laptop's copy", async || {
        to(&t.asked, &t.linked_mailbox).len() == 1
    })
    .await;
    has_keys(&t, &mut laptop).await;
    // From here on no post gets through.
    t.asked.hold_posts();
    keep();
    super::queue::kick(&t.inner, &t.bob_key, false);
    {
        let owed = super::owed::look(&mut *t.inner.lock().await, now_secs() + 3600);
        assert_eq!(owed, [(t.bob_key.clone(), false)]);
    }
    super::queue::kick(&t.inner, &t.bob_key, false);
    until("sealed for the laptop", async || {
        !t.inner.lock().await.history.outbox_for(&mailbox).is_empty()
    })
    .await;
    t.asked.set_net(Net::Down);
    cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &one.msg_id, "one, edited")
        .await
        .unwrap();
    {
        let mut s = t.inner.lock().await;
        let sess = &mut *s;
        let account = sess.account.as_mut().unwrap();
        let ids = vec!["from-bob".to_string()];
        let history = &mut sess.history;
        let ticks = t
            .client
            .place_delivered(account, history, "bob", &t.bob_key, ids);
        assert!(ticks.unwrap().queued);
        // (As something for him as a member of a group is queued.)
        let theirs = history.outbox_for(&bob);
        let group = client_core::Envelope {
            msg_id: "the group's".into(),
            ..theirs[0].clone()
        };
        history.outbox_push(vec![group], 0);
    }
    let two = send(&t.inner, "bob", "two").await;

    cmd::contacts::set_blocked_inner(&t.inner, "bob", true)
        .await
        .unwrap();
    {
        let s = t.inner.lock().await;
        let left = |h: &History, to: &str| -> Vec<String> {
            h.outbox_for(to).into_iter().map(|e| e.msg_id).collect()
        };
        for h in [&s.history, &s.read_history(s.account.as_ref().unwrap())] {
            assert_eq!(left(h, &bob), ["the group's"]);
            assert!(left(h, &mailbox).is_empty());
            assert_eq!(h.outbox_for(&t.linked_mailbox).len(), 1, "the edit");
            assert!(h.owes(&laptop.ratchet_ref().identity_key()));
            assert!(h.unsent_by_id(&two.msg_id).unwrap().failed.is_some());
            let edit = &h.pending_changes()[0];
            assert!(edit.aside.is_some() && edit.without.len() == 2, "for later");
        }
    }
    // Nor is anything said to him from here on.
    let peer = t.bob_key.as_str();
    let edit = cmd::chat::edit_inner(&t.inner, "bob", peer, &one.msg_id, "x").await;
    assert!(edit.unwrap_err().contains("blocked"));
    let delete = cmd::chat::delete_everyone_inner(&t.inner, "bob", peer, &one.msg_id).await;
    assert!(delete.unwrap_err().contains("blocked"));
    t.asked.drop_posts(1);
    t.asked.let_posts_in();
    t.asked.set_net(Net::Up);
    keep();
    came_back(&t.inner).await;
    until("the rest", async || {
        keep();
        t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
    assert_eq!(to(&t.asked, &bob).last().unwrap(), "the group's");
    assert!(to(&t.asked, &mailbox).is_empty());
    assert_eq!(t.inner.lock().await.history.pending_changes().len(), 1);
    let before = to(&t.asked, &bob).len();
    keep();

    cmd::contacts::set_blocked_inner(&t.inner, "bob", false)
        .await
        .unwrap();
    until("what waited for him", async || {
        keep();
        to(&t.asked, &mailbox).contains(&one.msg_id)
            && to(&t.asked, &bob).len() == before + 1
            && t.inner.lock().await.history.pending_changes().is_empty()
    })
    .await;
    let laptop = bodies(&t.asked, &mailbox, &mut laptop);
    assert!(
        laptop.contains(&Said::Text("one, edited".into())),
        "{laptop:?}"
    );
}

/// A device keeps the keys of 40 messages it has not seen; what comes later than that it cannot
/// open. Fifteen messages wait for Bob with an edit in the group he is in behind them, and one of a
/// message to him. He is blocked and let back in three times: the messages are sealed again each
/// time, past those 40. Everything that gets to him opens: what was sealed first goes first.
#[tokio::test]
async fn what_is_sealed_again_goes_behind_what_was_sealed_before() {
    let t = linked();
    let bob = identity_hash_for("bob");
    let keep = || t.keep_routes();
    keep();
    let one = send(&t.inner, "bob", "one").await;
    out(&t.inner, &one.msg_id).await;
    let of_group = cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "g".into(), None)
        .await
        .unwrap();
    until("both in", async || to(&t.asked, &bob).len() == 2).await;
    t.asked.refuse_posts(usize::MAX);
    let mut waiting = Vec::new();
    for n in 0..15 {
        waiting.push(send(&t.inner, "bob", &format!("w{n}")).await.msg_id);
    }
    until("sealed", async || {
        t.inner.lock().await.history.outbox_for(&bob).len() == 15
    })
    .await;
    let (group, id) = (t.group_id.clone(), of_group.msg_id.clone());
    cmd::group_changes::edit_group_inner(&t.inner, &group, &id, "g, edited")
        .await
        .unwrap();
    cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &one.msg_id, "one, edited")
        .await
        .unwrap();
    for _ in 0..3 {
        for blocked in [true, false] {
            cmd::contacts::set_blocked_inner(&t.inner, "bob", blocked)
                .await
                .unwrap();
        }
        for id in &waiting {
            super::queue::retry_send_inner(&t.inner, id).await.unwrap();
        }
        keep();
        until("sealed again", async || {
            let s = t.inner.lock().await;
            let mut all = s.history.unsent().iter();
            all.all(|m| m.sealed.is_some() && m.failed.is_none())
        })
        .await;
    }
    t.asked.refuse_posts(0);
    keep();
    came_back(&t.inner).await;
    until("everything out", async || {
        keep();
        let s = t.inner.lock().await;
        s.history.outbox_is_empty()
            && s.history.unsent().is_empty()
            && s.history.pending_changes().is_empty()
            && s.history.group_changes_in(&group).is_empty()
    })
    .await;
    let mut account = t.bob.lock().await;
    let got = events(&t.asked, &bob, &mut account);
    let edits = got.iter().filter(|e| {
        matches!(
            e,
            InboundEvent::MessageEdited { .. } | InboundEvent::GroupMessageEdited { .. }
        )
    });
    assert_eq!(edits.count(), 2);
    let texts = got.into_iter().map(said);
    let texts: Vec<_> = texts
        .filter(|s| matches!(s, Said::Text(t) if t.starts_with('w')))
        .collect();
    let all: Vec<_> = (0..15).map(|n| Said::Text(format!("w{n}"))).collect();
    assert_eq!(texts, all);
}
