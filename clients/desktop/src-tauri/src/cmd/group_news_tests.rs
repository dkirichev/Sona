//! What is done to a group is on the disk before anybody hears of it, everybody hears of it on
//! every device, in the order it was done, and wherever the process ends nobody is told anything
//! with a key that was used before.

use std::time::Duration;

use super::super::group_changes::*;
use super::super::group_circle::{circle, known, quiet, started, view, Circle};
use super::super::group_members::{add_to_group_inner, remove_group_member_inner};
use super::super::pins::pin_group_inner;
use super::super::queue::queue_tests::{came_back, ended, on_disk, out, until};
use super::super::reactions::react_group_inner;
use super::*;
use crate::call::test_relay::Net;

/// What somebody who is let in finds first.
const IN: &str = "You were added to the group";
const PICTURE: &str = "data:image/png;base64,iVBORw0KGgo=";

/// Written to the group; its id.
async fn says(c: &Circle, text: &str) -> String {
    let sent = cmd::groups::send_group_inner(&c.t.inner, c.group_id.clone(), text.into(), None);
    sent.await.unwrap().msg_id
}

async fn says_and_out(c: &Circle, text: &str) -> String {
    let id = says(c, text).await;
    c.with(out(&c.t.inner, &id)).await;
    id
}

/// How the group looks to Alice.
fn alices(c: &Circle, h: &History) -> String {
    view(h, &c.group_id, &c.t.alice_key, true)
}

/// All of it, with the network there: every device of everybody shows what Alice's phone does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whatever_is_done_to_a_group_shows_on_every_device_of_everybody() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "teh").await;
    let two = says_and_out(&c, "oops").await;
    edit_group_inner(inner, group, &one, "the").await.unwrap();
    react_group_inner(inner, group, &one, "👍", true)
        .await
        .unwrap();
    pin_group_inner(inner, group, &one, true).await.unwrap();
    delete_group_everyone_inner(inner, group, &two)
        .await
        .unwrap();
    rename_group_inner(inner, group, "walks").await.unwrap();
    let picture = Some(PICTURE.to_string());
    set_group_avatar_inner(inner, group, picture).await.unwrap();
    cmd::chat::set_group_timer_inner(inner, group, Some(3600))
        .await
        .unwrap();
    c.told().await;
    let shown = alices(&c, &inner.lock().await.history);
    assert_eq!(
        shown,
        format!(
            "walks [\"alice\", \"bob\"] timer Some(3600) picture {} [the (true, true) 👍!]",
            PICTURE.len()
        )
    );
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let there = view(
            &c.has(which).history,
            group,
            &c.t.alice_key,
            which.0 == "alice",
        );
        assert_eq!(there, shown, "{which:?}");
    }
    let undone = react_group_inner(inner, group, &one, "👍", false).await;
    undone.unwrap();
    c.told().await;
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let h = c.has(which).history;
        assert!(h.group_message(group, &one).unwrap().reactions.is_empty());
    }
    assert!(c
        .t
        .asked
        .posted
        .lock()
        .unwrap()
        .iter()
        .all(|e| e["to"] != *c.device(("carol", 0)).mailbox));
}

/// Without a network everything is done here, and kept through a restart; with it, everybody hears
/// of it in order: somebody added has the group before what is written to them, somebody removed
/// hears of that, and of two names only the last is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_done_without_a_network_goes_out_in_order_when_it_is_back() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "teh").await;
    c.told().await;
    let before = c.t.asked.posted.lock().unwrap().len();
    c.t.asked.set_net(Net::Down);
    let typed = says(&c, "tpyed").await;
    edit_group_inner(inner, group, &typed, "typed")
        .await
        .unwrap();
    edit_group_inner(inner, group, &one, "the").await.unwrap();
    rename_group_inner(inner, group, "wlaks").await.unwrap();
    rename_group_inner(inner, group, "walks").await.unwrap();
    add_to_group_inner(inner, group, "carol").await.unwrap();
    says(&c, "welcome").await;
    remove_group_member_inner(inner, group, "bob")
        .await
        .unwrap();
    says(&c, "bob is gone").await;
    let shown = alices(&c, &inner.lock().await.history);
    assert_eq!(alices(&c, &on_disk(inner).await), shown);
    assert_eq!(c.t.asked.posted.lock().unwrap().len(), before);
    // The process ends, and starts again with the network there.
    let dir = inner.lock().await.data_dir.clone();
    let again = started(&c, &dir).await;
    ended(inner).await;
    c.t.asked.set_net(Net::Up);
    let client = again.lock().await.client.clone().unwrap();
    known(&c, &client, async {
        came_back(&again).await;
        quiet(&again).await;
    })
    .await;
    let shown = alices(&c, &again.lock().await.history);
    for which in [("alice", 0), ("carol", 0)] {
        let r = c.has(which);
        let there = view(&r.history, group, &c.t.alice_key, which.0 == "alice");
        if which.0 == "alice" {
            assert_eq!(there, shown);
        }
        let names = |e: &&InboundEvent| matches!(e, InboundEvent::GroupRenamed { .. });
        assert!(r.events.iter().filter(names).count() <= 1, "{:?}", r.events);
    }
    let carol = c.has(("carol", 0));
    let first = &carol.events[0];
    assert!(
        matches!(first, InboundEvent::GroupRosterUpdate { .. }),
        "{first:?}"
    );
    let said = &carol.history.group(group).unwrap().messages;
    let said: Vec<&str> = said.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(
        said,
        [IN, "bob was removed", "welcome", "bob is gone"],
        "and nothing from before"
    );
    for which in [("bob", 0), ("bob", 1)] {
        let bob = c.has(which).history;
        let g = bob.group(group).unwrap();
        assert!(g.left, "{which:?} was not told");
        assert_eq!(bob.group_message(group, &one).unwrap().body, "the");
        assert!(!g.messages.iter().any(|m| m.body == "bob is gone"));
    }
}

/// The process dies just before any step of any write while a group is changed in every way there
/// is. What starts from the files as they were then, at a relay that has what had reached it by
/// then, tells everybody the rest, and what is done there next: each device can open all of it,
/// and ends with the group as it is here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_at_any_moment_uses_no_key_twice_and_loses_nothing() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let moments = c.moments().await;
    let one = says_and_out(&c, "teh").await;
    edit_group_inner(inner, group, &one, "the").await.unwrap();
    react_group_inner(inner, group, &one, "👍", true)
        .await
        .unwrap();
    c.told().await;
    pin_group_inner(inner, group, &one, true).await.unwrap();
    rename_group_inner(inner, group, "walks").await.unwrap();
    let picture = Some(PICTURE.to_string());
    set_group_avatar_inner(inner, group, picture).await.unwrap();
    c.told().await;
    let two = says(&c, "oops").await;
    delete_group_everyone_inner(inner, group, &two)
        .await
        .unwrap();
    add_to_group_inner(inner, group, "carol").await.unwrap();
    says(&c, "welcome").await;
    c.told().await;
    cmd::chat::set_group_timer_inner(inner, group, Some(3600))
        .await
        .unwrap();
    remove_group_member_inner(inner, group, "bob")
        .await
        .unwrap();
    c.told().await;
    says(&c, "bye").await;
    leave_group_inner(inner, group).await.unwrap();
    c.told().await;
    assert!(inner.lock().await.history.group(group).is_none());

    // (In this order: the last moment may be being taken, and counts what was posted at its end.)
    let moments = std::mem::take(&mut *moments.lock().unwrap());
    let posted = std::mem::take(&mut *c.t.asked.posted.lock().unwrap());
    println!("{} moments, {} posts", moments.len(), posted.len());
    // (How many there are is up to the disk: writes that wait for one another are one.)
    assert!(moments.len() > 30, "{}", moments.len());
    let mut kept = Vec::new(); // (a session's address is its name in the tasks' lists)
    let mut left = 0;
    for (at, (dir, had)) in moments.into_iter().enumerate() {
        let s = started(&c, &dir).await;
        let client = s.lock().await.client.clone().unwrap();
        *c.t.asked.posted.lock().unwrap() = posted[..had].to_vec();
        let still_in = s.lock().await.history.group(group).is_some();
        known(&c, &client, async {
            // What is done next takes the place of what was still to be told, or goes behind it:
            // were anything out that is not in these files, its key would now seal something else.
            if still_in {
                rename_group_inner(&s, group, "after that").await.unwrap();
            }
            came_back(&s).await;
            quiet(&s).await;
        })
        .await;
        let there = c.t.asked.posted.lock().unwrap().clone();
        left += there.len() - had;
        let h = &s.lock().await.history;
        let here = alices(&c, h);
        let gone = h.group(group).is_none();
        for which in [("alice", 0), ("bob", 0), ("bob", 1), ("carol", 0)] {
            let reads = c.reads(which, &there).history;
            let Some(g) = reads.group(group) else {
                // (Left on one device of ours, it is gone from the other.)
                assert!(which.0 == "carol" || which.0 == "alice" && gone, "at {at}");
                continue;
            };
            let out = !here.contains(&format!("{:?}", which.0));
            if gone {
                // We left: her other device knows, and whoever is in it by then counts her out.
                let alice = g.members.iter().any(|m| m.username == "alice");
                assert!(g.left || !alice, "at {at}, {had} posted: {which:?}");
            } else if out {
                assert!(g.left, "at {at}: {which:?} was not told");
            } else if which.0 != "carol" {
                let there = view(&reads, group, &c.t.alice_key, which.0 == "alice");
                assert_eq!(there, here, "at {at}: {which:?}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
        kept.push(s.clone());
    }
    println!("{left} posts made after a kill");
    assert!(left > 0);
}

/// Two messages are in for Bob and wait for Carol when one is edited and one deleted for everyone:
/// he hears of both, and she sees the one as it reads now and never the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_changed_or_deleted_while_it_is_partly_out() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    add_to_group_inner(inner, group, "carol").await.unwrap();
    c.told().await;
    let carol = c.device(("carol", 0)).mailbox.clone();
    c.t.asked.answer_to(Some((&carol, 429)));
    let (one, two) = (says(&c, "teh").await, says(&c, "oops").await);
    let has = |which, id: &str| c.has(which).history.group_message(group, id).is_some();
    c.with(until("in for bob", async || {
        has(("bob", 0), &two) && has(("bob", 1), &two)
    }))
    .await;
    edit_group_inner(inner, group, &one, "the").await.unwrap();
    let deleted = delete_group_everyone_inner(inner, group, &two).await;
    deleted.unwrap();
    c.t.asked.answer_to(None);
    c.told().await;
    let shown = alices(&c, &inner.lock().await.history);
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let there = view(
            &c.has(which).history,
            group,
            &c.t.alice_key,
            which.0 == "alice",
        );
        assert_eq!(there, shown, "{which:?}");
    }
    let hers = c.has(("carol", 0));
    let said = &hers.history.group(group).unwrap().messages;
    let said: Vec<&str> = said.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(said, [IN, "the"]);
    let never = |e: &InboundEvent| !matches!(e, InboundEvent::GroupMessage { msg_id, .. } if *msg_id == two);
    assert!(hers.events.iter().all(never));
}

/// The disk will not take it: the command says so, nothing is done here, and nobody is told — also
/// not later, when the disk works again.
#[tokio::test]
async fn what_cannot_be_saved_is_not_done() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "one").await;
    c.told().await;
    let shown = alices(&c, &inner.lock().await.history);
    let before = c.t.asked.posted.lock().unwrap().len();
    let beside = crate::privfile::beside(&inner.lock().await.history_path());
    // (Once the last write that worked is over: it has a file there.)
    until("the disk fails", async || {
        std::fs::create_dir(&beside).is_ok()
    })
    .await;
    rename_group_inner(inner, group, "walks").await.unwrap_err();
    edit_group_inner(inner, group, &one, "two")
        .await
        .unwrap_err();
    react_group_inner(inner, group, &one, "👍", true)
        .await
        .unwrap_err();
    add_to_group_inner(inner, group, "carol").await.unwrap_err();
    leave_group_inner(inner, group).await.unwrap_err();
    std::fs::remove_dir(&beside).unwrap();
    inner.lock().await.persist().unwrap();
    came_back(inner).await;
    c.told().await;
    assert_eq!(alices(&c, &inner.lock().await.history), shown);
    assert_eq!(c.t.asked.posted.lock().unwrap().len(), before);
    // The number of the list that was not signed for anybody is free.
    add_to_group_inner(inner, group, "carol").await.unwrap();
    c.told().await;
    let bob = c.has(("bob", 1)).history;
    assert_eq!(bob.group(group).unwrap().members.len(), 3);
}

/// The vault locks right after a change: whatever was not sealed by then goes at the unlock.
#[tokio::test]
async fn a_change_made_just_before_a_lock_goes_at_the_unlock() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    c.t.asked.set_net(Net::Down);
    rename_group_inner(inner, group, "walks").await.unwrap();
    let account = {
        let mut s = inner.lock().await;
        crate::chat_outbox::hand_over_at_lock(inner, &mut s);
        s.history = History::new();
        s.account.take().unwrap()
    };
    c.t.asked.set_net(Net::Up);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(c.t.asked.posted.lock().unwrap().is_empty());
    {
        let mut s = inner.lock().await;
        let sealed = std::fs::read(s.history_path()).unwrap();
        s.history = History::open(&account.data_key(), &sealed);
        s.account = Some(account);
        s.unlock_seq += 1;
        crate::delivery_link::all_is_read_for_tests(&mut s);
    }
    came_back(inner).await;
    c.told().await;
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        assert_eq!(c.has(which).history.group(group).unwrap().name, "walks");
    }
}

/// What was written before leaving goes out, and then that we left; the group is gone here at once.
/// A list its admin signs meanwhile does not bring it back.
#[tokio::test]
async fn what_was_written_before_leaving_goes_out_first() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    c.t.asked.set_net(Net::Down);
    let bye = says(&c, "bye").await;
    leave_group_inner(inner, group).await.unwrap();
    {
        let mut s = inner.lock().await;
        assert!(s.history.group(group).is_none() && s.history.unsent().is_empty());
        let account = s.account.as_ref().unwrap();
        let client = &c.t.client;
        let was = c.reads(("bob", 0), &[]).history;
        let was = was.group(group).unwrap();
        let admin = was.admin.as_ref().unwrap();
        let epoch = client.group_membership_epoch(account, admin, group, &was.members);
        let event = InboundEvent::GroupRosterUpdate {
            sender_identity_key: c.device(("bob", 0)).row.identity_key.clone(),
            epoch: epoch.unwrap(),
            name: "the group".into(),
            disappearing_secs: None,
            avatar: None,
            beside: None,
        };
        s.history.apply(&event);
        assert!(s.history.group(group).is_none());
    }
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    c.told().await;
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let r = c.has(which);
        // (To our own device, whenever: that it is gone from the list of chats as well.)
        let of_list = |e: &&InboundEvent| matches!(e, InboundEvent::SelfNews { .. });
        let news = r.events.iter().filter(of_list).count();
        assert_eq!(news, usize::from(which.0 == "alice"));
        let kinds: Vec<bool> = r
            .events
            .iter()
            .filter(|e| !of_list(e))
            .map(|e| match e {
                InboundEvent::GroupMessage { msg_id, body, .. } => {
                    assert_eq!((msg_id, body.as_str()), (&bye, "bye"));
                    false
                }
                InboundEvent::GroupMemberLeft { .. } => true,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(kinds, [false, true], "{which:?}");
    }
}

/// Two messages wait when Carol is let in, one of them sealed: they were written to Bob, and go to
/// him alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_written_before_somebody_was_let_in_is_not_for_them() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let bobs = c.device(("bob", 0)).mailbox.clone();
    c.t.asked.answer_to(Some((&bobs, 429)));
    let sealed = says(&c, "sealed").await;
    c.with(until("sealed", async || {
        inner.lock().await.history.sealed_waiting(group) == 1
    }))
    .await;
    c.t.asked.set_net(Net::Down);
    let typed = says(&c, "typed").await;
    add_to_group_inner(inner, group, "carol").await.unwrap();
    says(&c, "welcome").await;
    {
        let mut s = inner.lock().await;
        assert!(s.history.unsent_by_id(&typed).unwrap().sealed.is_none());
        // It is looked at again before it goes, and she is in the group by then.
        s.history.age_unsent_for_tests(60);
        s.persist().unwrap();
        s.history = s.read_history(s.account.as_ref().unwrap());
    }
    c.t.asked.answer_to(None);
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    c.told().await;
    let said = |which| {
        let there = c.has(which).history;
        let messages = &there.group(group).unwrap().messages;
        messages.iter().map(|m| m.body.clone()).collect::<Vec<_>>()
    };
    // (With the line that she was let in, where that got to them.)
    let bobs = ["sealed", "carol was added", "typed", "welcome"];
    assert_eq!(said(("bob", 0)), bobs);
    assert_eq!(said(("bob", 1)), bobs);
    assert_eq!(said(("carol", 0)), [IN, "welcome"]);
    assert!(inner.lock().await.history.unsent_by_id(&sealed).is_none());
}

/// The outbox is full of this group's own messages, which are not posted before their
/// recipients' devices were looked at again, and there is something to tell the group: the look is
/// made all the same, the messages go, and what there is to tell after them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_outbox_does_not_keep_a_group_waiting_for_itself() {
    use super::super::queue::queue_devices_tests::bobs_new_device;
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    for _ in 0..22 {
        let (row, _) = bobs_new_device(&c.t).await;
        c.bobs_more.lock().unwrap().push(row);
    }
    let one = says_and_out(&c, "one").await;
    c.told().await;
    c.t.asked.drop_posts(usize::MAX);
    for i in 0..16 {
        says(&c, &format!("m{i}")).await;
    }
    c.with(until("sealed", async || {
        inner.lock().await.history.sealed_waiting(group) == 16
    }))
    .await;
    assert!(inner.lock().await.history.outbox_load() >= client_core::history::OUTBOX_FULL);
    inner.lock().await.history.age_unsent_for_tests(60);
    react_group_inner(inner, group, &one, "👍", true)
        .await
        .unwrap();
    c.t.asked.drop_posts(0);
    came_back(inner).await;
    c.told().await;
    let bob = c.has(("bob", 1));
    assert_eq!(bob.events.len(), 1 + 16 + 1);
    let last = bob.events.last().unwrap();
    assert!(
        matches!(last, InboundEvent::GroupReaction { .. }),
        "{last:?}"
    );
}

/// More to tell than the outbox has room for: it goes as room is made, all of it, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_than_the_outbox_holds_goes_in_parts() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "one").await;
    c.t.asked.set_net(Net::Down);
    let n = 180; // for three devices each
    for i in 0..n {
        let emoji = format!("e{i}");
        react_group_inner(inner, group, &one, &emoji, true)
            .await
            .unwrap();
    }
    rename_group_inner(inner, group, "walks").await.unwrap();
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let watch = async {
        loop {
            let load = inner.lock().await.history.outbox_len();
            most.fetch_max(load, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        () = watch => unreachable!(),
        () = c.told() => {}
    }
    let most = most.load(std::sync::atomic::Ordering::SeqCst);
    assert!(most <= client_core::history::OUTBOX_FULL, "{most}");
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let r = c.has(which);
        assert_eq!(r.events.len(), 1 + n + 1, "{which:?}");
        let last = r.events.last().unwrap();
        assert!(matches!(last, InboundEvent::GroupRenamed { .. }));
    }
}

/// On a relay that does not know of devices each member gets one copy, saved before it is posted.
#[tokio::test]
async fn a_relay_without_devices_gets_one_copy_for_each_member() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    {
        let mut s = inner.lock().await;
        s.multi_device = false;
        s.prefs.relay_multi_device = Some(false);
    }
    c.t.asked.hold_posts();
    let one = says(&c, "teh").await;
    assert!(on_disk(inner).await.group_message(group, &one).is_some());
    edit_group_inner(inner, group, &one, "the").await.unwrap();
    rename_group_inner(inner, group, "walks").await.unwrap();
    until("sealed, and on the disk", async || {
        let disk = on_disk(inner).await;
        disk.groups_to_tell().is_empty() && disk.outbox_len() == 3
    })
    .await;
    assert!(c.t.asked.posted.lock().unwrap().is_empty());
    c.t.asked.let_posts_in();
    c.told().await;
    let bob = c.has(("bob", 0)).history;
    let g = bob.group(group).unwrap();
    assert_eq!(
        (g.name.as_str(), g.messages[0].body.as_str()),
        ("walks", "the")
    );
    assert_eq!(c.t.asked.posted.lock().unwrap().len(), 3);
}

/// Bob is linking a tablet. Whatever is done to the group meanwhile goes to everybody else at
/// once, and to the tablet when it has keys: all of it, in the order it was done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_device_without_keys_hears_of_everything_in_order_when_it_has_some() {
    use super::super::queue::queue_devices_tests::{has_keys, without_keys};
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let (row, mut tablet) = without_keys("bob");
    let mailbox = c.t.client.device_mailbox("bob", &row.device_id).unwrap();
    c.bobs_more.lock().unwrap().push(row.clone());
    c.known_to(&c.t.client);
    rename_group_inner(inner, group, "walks").await.unwrap();
    add_to_group_inner(inner, group, "carol").await.unwrap();
    c.told().await;
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    rename_group_inner(inner, group, "runs").await.unwrap();
    c.told().await;
    assert_eq!(c.has(("bob", 1)).history.group(group).unwrap().name, "runs");
    let at_tablet = || {
        let posted = c.t.asked.posted.lock().unwrap().clone();
        let its = posted.into_iter().filter(|e| e["to"] == *mailbox);
        its.collect::<Vec<_>>()
    };
    assert!(at_tablet().is_empty());
    // It is remembered through a restart, and looked for now and then.
    {
        let mut s = inner.lock().await;
        s.history = s.read_history(s.account.as_ref().unwrap());
        assert_eq!(
            cmd::owed::look(&mut s, now_secs()),
            [(group.to_string(), true)]
        );
    }
    has_keys(&c.t, &mut tablet).await;
    cmd::queue::kick(inner, group, true);
    c.with(until("told", async || at_tablet().len() >= 3)).await;
    c.told().await;
    let events = at_tablet().into_iter().map(|envelope| {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, &mut tablet) {
            client_core::Decoded::Event { event, .. } => event,
            other => panic!("{other:?}"),
        }
    });
    let events: Vec<InboundEvent> = events.collect();
    let seqs: Vec<Option<u64>> = events
        .iter()
        .map(|e| match e {
            InboundEvent::GroupRosterUpdate { epoch, .. } => Some(epoch.seq),
            InboundEvent::GroupRenamed { name, .. } if name == "runs" => None,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(seqs, [Some(1), Some(2), None]);
    let s = inner.lock().await;
    assert_eq!(s.history.group_changes_need(group).count(), 0);
}

/// Carol is let in after two messages: what is done to them then goes to Bob, who has them, and she
/// hears nothing of it. Of a message she has she hears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_an_older_message_does_not_go_to_somebody_new() {
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "a secret").await;
    let two = says_and_out(&c, "oops").await;
    add_to_group_inner(inner, group, "carol").await.unwrap();
    let three = says_and_out(&c, "welcoem").await;
    edit_group_inner(inner, group, &one, "another secret")
        .await
        .unwrap();
    delete_group_everyone_inner(inner, group, &two)
        .await
        .unwrap();
    edit_group_inner(inner, group, &three, "welcome")
        .await
        .unwrap();
    c.told().await;
    let shows = |which| {
        let there = c.has(which).history;
        let messages = &there.group(group).unwrap().messages;
        messages.iter().map(|m| m.body.clone()).collect::<Vec<_>>()
    };
    for which in [("alice", 0), ("bob", 0), ("bob", 1)] {
        let mut shown = shows(which);
        // The line that says so, once, wherever it stands among them.
        let line = match which.0 {
            "alice" => "You added carol",
            _ => "carol was added",
        };
        let lines = shown.iter().filter(|m| *m == line).count();
        assert_eq!(lines, 1, "{which:?}: {shown:?}");
        shown.retain(|m| m != line);
        assert_eq!(shown, ["another secret", "welcome"], "{which:?}");
    }
    assert_eq!(shows(("carol", 0)), [IN, "welcome"]);
    let of_old = |e: &&InboundEvent| {
        matches!(e, InboundEvent::GroupMessageEdited { msg_id, .. }
            | InboundEvent::GroupMessageDeleted { msg_id, .. } if [&one, &two].contains(&msg_id))
    };
    assert_eq!(c.has(("carol", 0)).events.iter().filter(of_old).count(), 0);
}

/// What the page is told when a group cannot hear of something: that nobody ever will, of what no
/// message can carry, while everything after it goes; and else, once until something gets
/// through again, that they have not yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_hears_of_what_a_group_cannot_be_told() {
    use super::super::changes::changes_tests::notices;
    let c = circle().await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let one = says_and_out(&c, "one").await;
    c.told().await;
    let long = "a".repeat(40_000);
    {
        let mut s = inner.lock().await;
        tell(&mut s, group, GroupNews::Renamed { name: &long });
        let (msg_id, emoji, add) = (one.as_str(), "👍", true);
        tell(&mut s, group, GroupNews::Reaction { msg_id, emoji, add });
    }
    notices();
    assert!(matches!(c.with(round(inner, group)).await, Step::Told));
    let notice = |why: &str, never: bool| serde_json::json!({ "convo": group, "group": "the group", "why": why, "never": never });
    let too_long = client_core::ClientError::TooLong.to_string();
    assert_eq!(notices(), [notice(&too_long, true)]);
    c.told().await;
    for n in [0, 1] {
        let there = c.has(("bob", n)).history;
        assert_eq!(there.group(group).unwrap().name, "the group");
        assert_eq!(there.group_message(group, &one).unwrap().reactions.len(), 1);
    }

    let snap = Snapshot::take(&*inner.lock().await).unwrap();
    stuck(inner, &snap, group, "no way").await;
    stuck(inner, &snap, group, "no way").await;
    assert_eq!(notices(), [notice("no way", false)], "once");
    // Something gets through: if it is stuck again after that, that is news.
    react_group_inner(inner, group, &one, "👍", false)
        .await
        .unwrap();
    c.told().await;
    stuck(inner, &snap, group, "no way").await;
    assert_eq!(notices(), [notice("no way", false)]);
}
