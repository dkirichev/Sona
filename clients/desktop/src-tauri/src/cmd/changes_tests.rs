//! An edit or a deletion of a 1:1 message goes to every device that has the message — theirs
//! and our own others — with the network there, gone, or gone for as long as it takes them to
//! link another device.

use std::sync::atomic::Ordering;
use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use super::*;
use crate::call::group_test_mesh::account;
use crate::call::test_relay::Net;
use crate::cmd::own_order_tests::{device, linked, Linked};

/// A device of Bob's that alice has a session with.
struct Theirs {
    account: Account,
    row: RosterDevice,
    mailbox: String,
}

async fn bobs_new_device(t: &Linked) -> Theirs {
    let mut theirs = bobs_device_without_keys(t);
    has_keys(t, &mut theirs).await;
    theirs
}

/// One that is being linked: there are no keys to open a session with it.
fn bobs_device_without_keys(t: &Linked) -> Theirs {
    let account = account("bob");
    let id = client_core::callstate::random_call_id();
    Theirs {
        row: device(&id, &account.ratchet_ref().identity_key()),
        mailbox: t.client.device_mailbox("bob", &id).unwrap(),
        account,
    }
}

async fn has_keys(t: &Linked, theirs: &mut Theirs) {
    let bundle = theirs.account.ratchet().create_bundle();
    let mut s = t.inner.lock().await;
    let alice = s.account.as_mut().unwrap();
    alice.ratchet().establish_outbound(&bundle).unwrap();
}

/// Bob on his primary device and `others`, as the relay has it from now on.
fn bob_has(t: &Linked, seq: u64, others: &[&Theirs]) {
    let mut devices = vec![device(client_core::PRIMARY_DEVICE_ID, &t.bob_key)];
    devices.extend(others.iter().map(|d| d.row.clone()));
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

async fn until(what: &str, mut is: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !is().await {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn send_out(t: &Linked, text: &str) -> String {
    let m = cmd::chat::send_inner(&t.inner, "bob".into(), text.into(), None)
        .await
        .unwrap();
    let outcome = cmd::queue::outcome(&t.inner, &m.msg_id, Duration::from_secs(40)).await;
    assert_eq!(outcome, cmd::queue::Outcome::Out);
    m.msg_id
}

/// Our other device has its copy, and we know (the network can go now: nothing is posted again).
async fn our_copy_is_out(t: &Linked) {
    until("our copy", async || {
        had(t, &t.linked_mailbox) == 1 && t.inner.lock().await.history.outbox_is_empty()
    })
    .await;
}

/// How many envelopes `mailbox` has had.
fn had(t: &Linked, mailbox: &str) -> usize {
    let posted = t.asked.posted.lock().unwrap();
    let to = |e: &&serde_json::Value| e["to"].as_str() == Some(mailbox);
    posted.iter().filter(to).count()
}

/// What a device that opens everything in `mailbox` shows of the conversation with `peer`.
async fn shows(
    t: &Linked,
    who: &mut Account,
    mailbox: &str,
    history: &mut History,
    peer: &str,
) -> Vec<String> {
    let posted: Vec<_> = {
        let posted = t.asked.posted.lock().unwrap();
        let to = |e: &&serde_json::Value| e["to"].as_str() == Some(mailbox);
        posted.iter().filter(to).cloned().collect()
    };
    for envelope in posted {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, who) {
            client_core::Decoded::Event { event, .. } => history.apply(&event),
            other => panic!("{other:?}"),
        }
    }
    let shown = history.messages(peer).iter();
    shown.map(|m| m.body.clone()).collect()
}

/// A history that knows alice as a contact.
fn knows_alice(t: &Linked) -> History {
    let mut h = History::new();
    h.pin_contact("alice", &t.alice_key, false);
    h
}

/// The history of our own linked device.
fn our_other(t: &Linked) -> History {
    let mut h = History::new();
    h.set_self_device(&t.devices[1].device_id, false);
    h.set_self_primary_key(&t.alice_key);
    h.pin_roster("alice", 0, 1, &t.alice_key, t.devices.clone())
        .unwrap();
    h
}

#[tokio::test]
async fn an_edit_and_a_deletion_go_to_all_their_devices_and_ours() {
    let t = linked();
    t.keep_routes();
    let mut laptop = bobs_new_device(&t).await;
    bob_has(&t, 1, &[&laptop]);
    let kept = send_out(&t, "teh").await;
    let gone = send_out(&t, "oops").await;
    cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &kept, "the")
        .await
        .unwrap();
    cmd::chat::delete_everyone_inner(&t.inner, "bob", &t.bob_key, &gone)
        .await
        .unwrap();
    let primary = identity_hash_for("bob");
    for mailbox in [&primary, &laptop.mailbox, &t.linked_mailbox] {
        until("two messages and two changes", async || {
            had(&t, mailbox) == 4
        })
        .await;
    }
    let mut h = knows_alice(&t);
    let at = laptop.mailbox.clone();
    let shown = shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    assert_eq!(shown, ["the"]);
    let mut h = our_other(&t);
    let mut ours = t.linked.lock().await;
    let shown = shows(&t, &mut ours, &t.linked_mailbox, &mut h, &t.bob_key).await;
    assert_eq!(shown, ["the"]);
    until("nothing left to say", async || {
        t.inner.lock().await.history.pending_changes().is_empty()
    })
    .await;
}

/// Deleted with no network, the app closed; Bob links a tablet (which takes the message over
/// from his history) before either is back.
#[tokio::test]
async fn a_deletion_made_offline_reaches_a_device_linked_before_it_goes() {
    let t = linked();
    t.keep_routes();
    let (laptop, mut tablet) = (bobs_new_device(&t).await, bobs_new_device(&t).await);
    bob_has(&t, 1, &[&laptop]);
    let id = send_out(&t, "oops").await;
    our_copy_is_out(&t).await;
    t.asked.set_net(Net::Down);
    cmd::chat::delete_everyone_inner(&t.inner, "bob", &t.bob_key, &id)
        .await
        .unwrap();
    // On the disk, both what is sealed and what is still to be asked.
    let on_disk = {
        let s = t.inner.lock().await;
        let sealed = std::fs::read(s.history_path()).unwrap();
        History::open(&s.account.as_ref().unwrap().data_key(), &sealed)
    };
    assert!(on_disk.message(&t.bob_key, &id).is_none());
    assert_eq!(on_disk.outbox_len(), 3, "theirs and ours");
    assert_eq!(on_disk.pending_changes().len(), 1);
    bob_has(&t, 2, &[&laptop, &tablet]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    t.asked.set_net(Net::Up);
    cmd::queue::resume(&t.inner, &t.client).await;
    for (mailbox, n) in [
        (&laptop.mailbox, 2),
        (&tablet.mailbox, 1),
        (&t.linked_mailbox, 2),
    ] {
        until("the deletion", async || had(&t, mailbox) == n).await;
    }
    let mut h = knows_alice(&t);
    h.record(&t.alice_key, Direction::Incoming, &id, "oops", 1);
    let at = tablet.mailbox.clone();
    let shown = shows(&t, &mut tablet.account, &at, &mut h, &t.alice_key).await;
    assert!(shown.is_empty());
    until("nothing left to say", async || {
        t.inner.lock().await.history.pending_changes().is_empty()
    })
    .await;
}

/// Deleted while its copies are on their way out: whoever gets one gets the deletion behind it,
/// and what had not gone does not go.
#[tokio::test]
async fn a_message_deleted_while_its_copies_go_out_is_gone_everywhere() {
    let t = linked();
    t.keep_routes();
    let mut laptop = bobs_new_device(&t).await;
    bob_has(&t, 1, &[&laptop]);
    t.asked.hold_posts();
    let m = cmd::chat::send_inner(&t.inner, "bob".into(), "oops".into(), None)
        .await
        .unwrap();
    // (Our other device's copy is due up to some seconds later, or at once.)
    until("what is due is being posted", async || {
        let due = t.inner.lock().await.history.outbox_due(now_secs()).len();
        due >= 2 && t.asked.holding.load(Ordering::SeqCst) == due
    })
    .await;
    cmd::chat::delete_everyone_inner(&t.inner, "bob", &t.bob_key, &m.msg_id)
        .await
        .unwrap();
    t.asked.let_posts_in();
    let primary = identity_hash_for("bob");
    for mailbox in [&primary, &laptop.mailbox] {
        until("message and deletion", async || had(&t, mailbox) == 2).await;
    }
    let mut h = knows_alice(&t);
    let at = laptop.mailbox.clone();
    let shown = shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    assert!(shown.is_empty());
    // (It gets the deletion alone, or behind its copy if that was on its way as well.)
    until("our other device", async || {
        let all_out = t.inner.lock().await.history.outbox_is_empty();
        all_out && had(&t, &t.linked_mailbox) >= 1
    })
    .await;
    let mut h = our_other(&t);
    let mut ours = t.linked.lock().await;
    let shown = shows(&t, &mut ours, &t.linked_mailbox, &mut h, &t.bob_key).await;
    assert!(shown.is_empty());
}

/// "Delete for both", offline: all their devices hear of it, and what is written afterwards
/// comes after it on each — also on one that was not known when the chat was deleted.
#[tokio::test]
async fn deleting_a_chat_for_both_goes_everywhere_and_before_what_is_new() {
    let t = linked();
    t.keep_routes();
    let (laptop, mut tablet) = (bobs_new_device(&t).await, bobs_new_device(&t).await);
    bob_has(&t, 1, &[&laptop]);
    send_out(&t, "old").await;
    our_copy_is_out(&t).await;
    t.asked.set_net(Net::Down);
    cmd::contacts::delete_chat_inner(&t.inner, "bob", &t.bob_key, true)
        .await
        .unwrap();
    {
        let mut s = t.inner.lock().await;
        assert!(s.history.messages(&t.bob_key).is_empty());
        s.history.pin_contact("bob", &t.bob_key, false);
    }
    let new = cmd::chat::send_inner(&t.inner, "bob".into(), "new".into(), None)
        .await
        .unwrap();
    bob_has(&t, 2, &[&laptop, &tablet]);
    t.asked.set_net(Net::Up);
    cmd::queue::resume(&t.inner, &t.client).await;
    let outcome = cmd::queue::outcome(&t.inner, &new.msg_id, Duration::from_secs(40)).await;
    assert_eq!(outcome, cmd::queue::Outcome::Out);
    until("both", async || had(&t, &tablet.mailbox) == 2).await;
    let mut h = knows_alice(&t);
    h.record(&t.alice_key, Direction::Incoming, "old", "old", 1);
    let at = tablet.mailbox.clone();
    let shown = shows(&t, &mut tablet.account, &at, &mut h, &t.alice_key).await;
    assert_eq!(shown, ["new"]);
    // (Four: that the chat is deleted is said once more, in the way v0.1.75 does not know.)
    until("our copies", async || had(&t, &t.linked_mailbox) == 4).await;
    let mut h = our_other(&t);
    let mut ours = t.linked.lock().await;
    let shown = shows(&t, &mut ours, &t.linked_mailbox, &mut h, &t.bob_key).await;
    assert_eq!(shown, ["new"]);
}

/// "Delete for both" with somebody who is blocked: our own devices hear of it and they do not,
/// though the block goes with the contact.
#[tokio::test]
async fn deleting_a_chat_for_both_tells_a_blocked_contact_nothing() {
    let t = linked();
    t.keep_routes();
    bob_has(&t, 1, &[]);
    send_out(&t, "old").await;
    until("our copy", async || had(&t, &t.linked_mailbox) == 1).await;
    let bob = identity_hash_for("bob");
    let before = had(&t, &bob);
    cmd::contacts::set_blocked_inner(&t.inner, "bob", true)
        .await
        .unwrap();
    cmd::contacts::delete_chat_inner(&t.inner, "bob", &t.bob_key, true)
        .await
        .unwrap();
    until("our other device", async || {
        let s = t.inner.lock().await;
        let done = s.history.pending_changes().is_empty() && s.history.outbox_is_empty();
        // (And of the block, and once more of the deletion: `cmd::own`.)
        done && s.history.note_news().is_empty() && had(&t, &t.linked_mailbox) >= 3
    })
    .await;
    assert_eq!(had(&t, &bob), before);
    let mut h = our_other(&t);
    h.record(&t.bob_key, Direction::Outgoing, "older", "older", 1);
    let mut ours = t.linked.lock().await;
    let shown = shows(&t, &mut ours, &t.linked_mailbox, &mut h, &t.bob_key).await;
    assert!(shown.is_empty(), "{shown:?}");
}

/// A text longer than a message can be is refused where it is written, in words that say how
/// much fits: nothing is recorded and nothing goes out.
#[tokio::test]
async fn a_text_too_long_for_a_message_is_refused_at_once() {
    let t = linked();
    t.keep_routes();
    bob_has(&t, 1, &[]);
    let m = send_out(&t, "short").await;
    let long = "a".repeat(client_core::textlimit::MAX_TEXT + 1);
    let sent = cmd::chat::send_inner(&t.inner, "bob".into(), long.clone(), None).await;
    let why = sent.err().expect("refused");
    assert_eq!(cmd::checks::text_too_long(long.clone()), Some(why.clone()));
    assert!(
        why.contains(&client_core::textlimit::MAX_TEXT.to_string()),
        "{why}"
    );
    let edited = cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &m, &long).await;
    assert_eq!(edited.err(), Some(why));
    let s = t.inner.lock().await;
    let bodies: Vec<_> = s
        .history
        .messages(&t.bob_key)
        .iter()
        .map(|m| m.body.clone())
        .collect();
    assert_eq!(bodies, ["short"]);
    assert!(s.history.unsent().is_empty() && s.history.pending_changes().is_empty());
}

/// Bob links a laptop: it has the messages from his phone's history, and no keys at the relay
/// for longer than anybody asks all the time. What was edited and deleted meanwhile, and what was
/// sent, it gets as it is once it has keys — also after a restart here.
#[tokio::test]
async fn a_device_without_keys_hears_of_changes_once_it_has_some() {
    let t = linked();
    t.keep_routes();
    bob_has(&t, 1, &[]);
    let (kept, gone) = (send_out(&t, "teh").await, send_out(&t, "oops").await);
    let mut laptop = bobs_device_without_keys(&t);
    bob_has(&t, 2, &[&laptop]);
    let (owed, never) = (send_out(&t, "tow").await, send_out(&t, "no").await);
    for (id, text) in [(&kept, "the"), (&owed, "two")] {
        cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, id, text)
            .await
            .unwrap();
    }
    for id in [&gone, &never] {
        cmd::chat::delete_everyone_inner(&t.inner, "bob", &t.bob_key, id)
            .await
            .unwrap();
    }
    // Four minutes of asking for them later.
    let mut since = HashMap::new();
    bob_has(&t, 2, &[&laptop]);
    assert!(!round(&t.inner, &mut since).await);
    assert_eq!(since.len(), 4);
    since.values_mut().for_each(|at| *at -= KEYLESS_FOR);
    bob_has(&t, 2, &[&laptop]);
    assert!(round(&t.inner, &mut since).await, "nothing to be asked now");
    {
        let mut s = t.inner.lock().await;
        s.history = s.read_history(s.account.as_ref().unwrap());
        let aside = |c: &PendingChange| c.aside.is_some();
        assert!(s.history.pending_changes().iter().all(aside));
        assert_eq!(s.history.pending_changes().len(), 4);
        assert!(s.history.owes(&laptop.row.identity_key));
    }
    assert_eq!(had(&t, &laptop.mailbox), 0);

    has_keys(&t, &mut laptop).await;
    t.keep_routes();
    bob_has(&t, 2, &[&laptop]);
    cmd::queue::resume(&t.inner, &t.client).await;
    until("a message and four changes", async || {
        had(&t, &laptop.mailbox) == 5
    })
    .await;
    let mut h = knows_alice(&t);
    for (id, text) in [(&kept, "teh"), (&gone, "oops")] {
        h.record(&t.alice_key, Direction::Incoming, id, text, 1);
    }
    let at = laptop.mailbox.clone();
    let shown = shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    assert_eq!(shown, ["the", "two"]);
    let s = t.inner.lock().await;
    assert!(s.history.pending_changes().is_empty());
    assert!(!s.history.owes(&laptop.row.identity_key));
}

/// The same when the device is owed no message, only a change: nothing is sent in that
/// conversation, and it is told all the same.
#[tokio::test]
async fn a_device_that_is_owed_only_a_change_is_told_too() {
    let t = linked();
    t.keep_routes();
    bob_has(&t, 1, &[]);
    let id = send_out(&t, "teh").await;
    let mut laptop = bobs_device_without_keys(&t);
    bob_has(&t, 2, &[&laptop]);
    cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &id, "the")
        .await
        .unwrap();
    let mut since = HashMap::new();
    assert!(!round(&t.inner, &mut since).await);
    since.values_mut().for_each(|at| *at -= KEYLESS_FOR);
    bob_has(&t, 2, &[&laptop]);
    assert!(round(&t.inner, &mut since).await, "nothing to be asked now");
    assert!(!t.inner.lock().await.history.owes(&laptop.row.identity_key));

    has_keys(&t, &mut laptop).await;
    t.keep_routes();
    bob_has(&t, 2, &[&laptop]);
    cmd::queue::resume(&t.inner, &t.client).await;
    until("the change", async || had(&t, &laptop.mailbox) == 1).await;
    let mut h = knows_alice(&t);
    h.record(&t.alice_key, Direction::Incoming, &id, "teh", 1);
    let at = laptop.mailbox.clone();
    let shown = shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    assert_eq!(shown, ["the"]);
    let s = t.inner.lock().await;
    assert!(s.history.pending_changes().is_empty());
}

/// Edited while it waits, failed, edited again and sent again: they read what it says last, on
/// every device, and nothing of the edit from before is on its way.
#[tokio::test]
async fn an_edit_of_a_message_that_failed_does_not_come_after_a_later_one() {
    let t = linked();
    t.keep_routes();
    let mut laptop = bobs_new_device(&t).await;
    bob_has(&t, 1, &[&laptop]);
    t.asked.refuse_posts(1_000);
    let sent = cmd::chat::send_inner(&t.inner, "bob".into(), "one".into(), None);
    let id = sent.await.unwrap().msg_id;
    until("sealed", async || {
        let s = t.inner.lock().await;
        let m = s.history.unsent_by_id(&id);
        m.is_some_and(|m| m.sealed.is_some())
    })
    .await;
    let edit = async |text: &str| {
        cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &id, text)
            .await
            .unwrap()
    };
    edit("two").await;
    until("it fails", async || {
        let mut s = t.inner.lock().await;
        // (With a copy being posted at that moment they may have it, and its edits go on.)
        if s.history.unsent_by_id(&id).unwrap().posts != Default::default() {
            return false;
        }
        assert_eq!(s.history.outbox_len(), 6, "a message and an edit for three");
        assert_eq!(s.history.fail_unsent(&t.bob_key, "blocked"), [&*id]);
        assert_eq!(s.history.outbox_len(), 0);
        assert!(s.history.pending_changes().is_empty());
        true
    })
    .await;
    edit("three").await;
    cmd::queue::retry_send_inner(&t.inner, &id).await.unwrap();
    t.asked.refuse_posts(0);
    let outcome = cmd::queue::outcome(&t.inner, &id, Duration::from_secs(40)).await;
    assert_eq!(outcome, cmd::queue::Outcome::Out);
    until("our copy", async || had(&t, &t.linked_mailbox) >= 1).await;
    let mut h = knows_alice(&t);
    let at = laptop.mailbox.clone();
    let shown = shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    assert_eq!(shown, ["three"]);
    let mut h = our_other(&t);
    let mut ours = t.linked.lock().await;
    let shown = shows(&t, &mut ours, &t.linked_mailbox, &mut h, &t.bob_key).await;
    assert_eq!(shown, ["three"]);
}

/// What the page was told since the last look of changes that did not get to them.
pub(crate) fn notices() -> Vec<serde_json::Value> {
    let said = crate::engine::observed::take();
    let said = said
        .iter()
        .filter_map(|e| e.strip_prefix("emit change_failed "));
    said.map(|e| serde_json::from_str(e).unwrap()).collect()
}

/// An edit and a deletion wait for Bob when he is blocked: he does not get them, and the user, who
/// saw them happen, is told, once, of the deletion. Nothing is said if he had them.
#[tokio::test]
async fn the_page_hears_of_a_change_that_a_block_took_back() {
    let t = linked();
    t.keep_routes();
    bob_has(&t, 1, &[]);
    let (one, two) = (send_out(&t, "teh").await, send_out(&t, "oops").await);
    until("our copies", async || had(&t, &t.linked_mailbox) == 2).await;
    t.asked.set_net(Net::Down);
    cmd::chat::edit_inner(&t.inner, "bob", &t.bob_key, &one, "the")
        .await
        .unwrap();
    cmd::chat::delete_everyone_inner(&t.inner, "bob", &t.bob_key, &two)
        .await
        .unwrap();
    notices();
    let block = async |blocked| {
        cmd::contacts::set_blocked_inner(&t.inner, "bob", blocked)
            .await
            .unwrap()
    };
    block(true).await;
    let why = cmd::checks::blocked("bob");
    let deletion = serde_json::json!({ "convo": t.bob_key, "what": "deletion", "why": why });
    assert_eq!(notices(), [deletion]);
    // It goes once he is not blocked; after that a block takes nothing back.
    t.asked.set_net(Net::Up);
    block(false).await;
    until("both are in", async || {
        t.keep_routes();
        bob_has(&t, 1, &[]);
        let s = t.inner.lock().await;
        s.history.pending_changes().is_empty() && s.history.outbox_is_empty()
    })
    .await;
    block(true).await;
    assert_eq!(notices(), [] as [serde_json::Value; 0]);
}

/// A reaction waits for Bob when he is blocked: he does not get it, and does when he is not
/// blocked any more, also after a restart.
#[tokio::test]
async fn a_reaction_that_a_block_took_back_goes_when_it_ends() {
    let t = linked();
    t.keep_routes();
    let mut laptop = bobs_new_device(&t).await;
    bob_has(&t, 1, &[&laptop]);
    let one = send_out(&t, "one").await;
    our_copy_is_out(&t).await;
    t.asked.set_net(Net::Down);
    for (emoji, add) in [("👍", true), ("🎉", true), ("🎉", false)] {
        t.keep_routes();
        bob_has(&t, 1, &[&laptop]);
        cmd::reactions::react_inner(&t.inner, "bob", &t.bob_key, &one, emoji, add)
            .await
            .unwrap();
    }
    cmd::contacts::set_blocked_inner(&t.inner, "bob", true)
        .await
        .unwrap();
    t.asked.set_net(Net::Up);
    cmd::queue::resume(&t.inner, &t.client).await;
    // (The message, three times the reaction, and that he is blocked.)
    until("ours", async || had(&t, &t.linked_mailbox) == 5).await;
    assert_eq!(had(&t, &laptop.mailbox), 1, "blocked");
    {
        let mut s = t.inner.lock().await;
        s.history = s.read_history(s.account.as_ref().unwrap());
    }
    cmd::contacts::set_blocked_inner(&t.inner, "bob", false)
        .await
        .unwrap();
    until("as they stand", async || {
        t.keep_routes();
        bob_has(&t, 1, &[&laptop]);
        had(&t, &laptop.mailbox) == 3 && had(&t, &identity_hash_for("bob")) == 3
    })
    .await;
    let mut h = knows_alice(&t);
    let at = laptop.mailbox.clone();
    shows(&t, &mut laptop.account, &at, &mut h, &t.alice_key).await;
    let m = h.message(&t.alice_key, &one).unwrap();
    let reactions: Vec<&str> = m.reactions.iter().map(|r| r.emoji.as_str()).collect();
    assert_eq!(reactions, ["👍"]);
}
