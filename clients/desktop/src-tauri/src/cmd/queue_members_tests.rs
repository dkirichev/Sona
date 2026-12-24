//! Sending (`cmd::queue`) to a group with a member who cannot be reached: everybody else gets
//! the message, and the thread says once whom it does not reach.

use std::time::Duration;

use super::queue_devices_tests::{has_keys, to, without_keys};
use super::queue_tests::{out, until};
use super::*;
use crate::call::group_test_mesh::group_with;
use crate::cmd::own_order_tests::{linked, Linked};

/// Alice in a group with `members`; its id.
async fn group_of(t: &Linked, members: &[(&str, &str)]) -> String {
    let mut s = t.inner.lock().await;
    let alice = s.account.as_ref().unwrap();
    let g = group_with(
        alice,
        members,
        client_core::callstate::CALL_RING_TIMEOUT_SECS,
    );
    let signing = alice.ratchet_ref().signing_key();
    s.history.know_this_device(&t.alice_key, &signing);
    s.history.adopt_group_epoch(&g.epoch);
    g.group_id
}

async fn say(t: &Linked, group_id: &str, text: &str) -> String {
    cmd::groups::send_group_inner(&t.inner, group_id.into(), text.into(), None)
        .await
        .unwrap()
        .msg_id
}

async fn system_lines(t: &Linked, group_id: &str) -> Vec<String> {
    let s = t.inner.lock().await;
    let messages = &s.history.group(group_id).unwrap().messages;
    let lines = messages.iter().filter(|m| m.system);
    lines.map(|m| m.body.clone()).collect()
}

#[tokio::test]
async fn a_member_who_cannot_be_reached_keeps_the_message_from_nobody_else() {
    let t = linked();
    t.keep_routes();
    let group_id = group_of(&t, &[("bob", &t.bob_key), ("ghost", "ghost-key")]).await;
    let mut sent = Vec::new();
    for text in ["one", "two"] {
        let id = say(&t, &group_id, text).await;
        out(&t.inner, &id).await;
        sent.push(id);
    }
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), sent);
    assert!(to(&t.asked, &identity_hash_for("ghost")).is_empty());
    let said = system_lines(&t, &group_id).await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("“ghost”"), "{said:?}");
}

/// Nobody at all is not "sent".
#[tokio::test]
async fn a_message_that_would_reach_nobody_fails_and_says_why() {
    let t = linked();
    t.keep_routes();
    let group_id = group_of(&t, &[("ghost", "ghost-key")]).await;
    let id = say(&t, &group_id, "one").await;
    let came = outcome(&t.inner, &id, Duration::from_secs(40)).await;
    let Outcome::Failed(why) = came else {
        panic!("{came:?}");
    };
    assert!(why.contains("nobody in this group can be reached"), "{why}");
}

/// Alice changed her username: the group lists her under the old one, which still leads to her.
/// Her messages do not wait for keys of her own.
#[tokio::test]
async fn a_message_goes_out_to_a_group_that_lists_us_under_an_older_username() {
    let t = linked();
    t.keep_routes();
    let group_id = group_of(&t, &[("bob", &t.bob_key)]).await;
    t.renamed("alicia").await;
    let id = say(&t, &group_id, "one").await;
    out(&t.inner, &id).await;
    assert_eq!(to(&t.asked, &identity_hash_for("bob")), [id]);
    assert_eq!(system_lines(&t, &group_id).await, Vec::<String>::new());
}

/// As if everything somebody waits for had been waiting for `secs` longer.
async fn time_passes(t: &Linked, secs: u64) {
    let mut s = t.inner.lock().await;
    let mut all = serde_json::to_value(&s.history).unwrap();
    for list in ["owed", "group_changes"] {
        let its = all.get_mut(list).and_then(|l| l.as_array_mut());
        for one in its.into_iter().flatten() {
            one["since"] = (one["since"].as_u64().unwrap() - secs).into();
        }
    }
    s.history = serde_json::from_value(all).unwrap();
}

/// As the session's loop does now and then.
async fn looks(t: &Linked) {
    let due = {
        let mut s = t.inner.lock().await;
        s.owed = Default::default();
        crate::cmd::owed::look(&mut s, now_secs())
    };
    for (convo, group) in due {
        kick(&t.inner, &convo, group);
    }
}

/// Dave's account is listed and the relay has no keys for it: it was deleted, or his device is not
/// set up. Bob gets what is written to the group, and hears what is done to it, at once. Dave is
/// owed both. The thread says so when the relay has been saying it for some minutes, once; and when
/// he has keys after all he gets everything, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_without_keys_keeps_nothing_from_anybody_else() {
    let t = linked();
    let (row, mut dave) = without_keys("dave");
    let row = client_core::history::RosterDevice {
        device_id: client_core::PRIMARY_DEVICE_ID.into(),
        ..row
    };
    let daves = identity_hash_for("dave");
    let keep = || {
        t.keep_routes();
        let known = super::super::group_circle::resolved(std::slice::from_ref(&row));
        t.client.keep_resolve_for_tests("dave", known);
    };
    keep();
    let bob = identity_hash_for("bob");
    let group_id = group_of(&t, &[("bob", &t.bob_key), ("dave", &row.identity_key)]).await;
    let one = say(&t, &group_id, "one").await;
    out(&t.inner, &one).await;
    assert_eq!(to(&t.asked, &bob), std::slice::from_ref(&one));
    keep();
    cmd::group_changes::rename_group_inner(&t.inner, &group_id, "walks")
        .await
        .unwrap();
    until("bob has heard of it", async || {
        to(&t.asked, &bob).len() == 2
    })
    .await;
    assert!(to(&t.asked, &daves).is_empty());
    let renamed = "You renamed the group to \"walks\"";
    looks(&t).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(system_lines(&t, &group_id).await, [renamed], "too early");
    for _ in 0..2 {
        time_passes(&t, 300).await;
        keep();
        looks(&t).await;
        until("said", async || system_lines(&t, &group_id).await.len() > 1).await;
        keep();
        let id = say(&t, &group_id, "more").await;
        out(&t.inner, &id).await;
    }
    let said = system_lines(&t, &group_id).await;
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].contains("no keys for “dave”"), "{said:?}");
    has_keys(&t, &mut dave).await;
    keep();
    looks(&t).await;
    until("what he missed", async || {
        keep();
        to(&t.asked, &daves).len() == 4
    })
    .await;
    let events = opened(&t, &daves, &mut dave);
    let got: Vec<&str> = events
        .iter()
        .map(|e| match e {
            InboundEvent::GroupMessage { body, .. } => body.as_str(),
            InboundEvent::GroupRenamed { name, .. } => name.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, ["one", "more", "more", "walks"]);
    let s = t.inner.lock().await;
    assert!(!s.history.owes(&row.identity_key));
    assert_eq!(s.history.group_changes_need(&group_id).count(), 0);
    assert!(s.history.group(&group_id).unwrap().left_out.is_empty());
}

/// What reached `mailbox`, opened there.
fn opened(t: &Linked, mailbox: &str, account: &mut Account) -> Vec<InboundEvent> {
    let posted = t.asked.posted.lock().unwrap().clone();
    let theirs = posted.iter().filter(|e| e["to"].as_str() == Some(mailbox));
    let opened = theirs.map(|envelope| {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        match client_core::decode_frame(&frame, account) {
            client_core::Decoded::Event { event, .. } => event,
            other => panic!("{other:?}"),
        }
    });
    opened.collect()
}
