//! Sending (`cmd::queue`) to a group with a member who cannot be reached: everybody else gets
//! the message, and the thread says once whom it does not reach.

use std::time::Duration;

use super::queue_devices_tests::to;
use super::queue_tests::out;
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
