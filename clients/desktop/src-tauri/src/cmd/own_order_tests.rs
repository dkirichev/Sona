//! Our own devices' copies reach them in the order they were sealed. A message's self-sync
//! copy waits in the durable outbox for its privacy jitter; what is sealed to the same
//! linked device after it — a read receipt's copy, a group message's, a group change's —
//! must not get there first: with that session turning underneath it (the two devices
//! answering each other, as read receipts do), a copy that arrives late after enough of its
//! session's later traffic can no longer be opened there.

use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use crate::call::group_test_mesh::{account, group_with, room_recorder, Asked};
use crate::*;

/// Alice on her primary, with a linked device of her own and a contact Bob (in a group with
/// her), against a stand-in relay that writes down what is posted. Her KT resolves are
/// stood in for (`keep_routes`): the stand-in has no log.
pub(super) struct Linked {
    pub(super) inner: Arc<Mutex<Session>>,
    pub(super) client: Arc<Client>,
    pub(super) asked: Asked,
    /// The linked device, to open what reaches it.
    pub(super) linked: Mutex<crypto_core::Account>,
    pub(super) linked_mailbox: String,
    pub(super) alice_key: String,
    pub(super) bob_key: String,
    pub(super) devices: Vec<RosterDevice>,
    pub(super) group_id: String,
}

pub(super) fn device(device_id: &str, key: &str) -> RosterDevice {
    RosterDevice {
        device_id: device_id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    }
}

pub(super) fn linked() -> Linked {
    let (client, asked) = room_recorder();
    // Our linked device's id in our roster: one per test, so tests running at once never
    // share its mailbox (the outbox drain's bookkeeping is per process).
    let linked_id = client_core::callstate::random_call_id();
    let (mut alice, mut linked, mut bob) = (account("alice"), account("alice"), account("bob"));
    let alice_key = alice.ratchet_ref().identity_key();
    let bob_key = bob.ratchet_ref().identity_key();
    let devices = vec![
        device(client_core::PRIMARY_DEVICE_ID, &alice_key),
        device(&linked_id, &linked.ratchet_ref().identity_key()),
    ];
    let bundle = linked.ratchet().create_bundle();
    alice.ratchet().establish_outbound(&bundle).unwrap();
    let bundle = bob.ratchet().create_bundle();
    alice.ratchet().establish_outbound(&bundle).unwrap();
    let g = group_with(
        &alice,
        &[("bob", &bob_key)],
        client_core::callstate::CALL_RING_TIMEOUT_SECS,
    );
    let mut s = Session::default();
    assert!(matches!(
        s.history.adopt_group_epoch(&g.epoch),
        client_core::GroupEpochOutcome::Created
    ));
    s.history.pin_contact("bob", &bob_key, true);
    s.history
        .pin_roster("alice", 0, 1, &alice_key, devices.clone())
        .unwrap();
    s.multi_device = true;
    s.client = Some(client.clone());
    s.data_dir = std::env::temp_dir().join(format!(
        "sona-own-order-{}-{}",
        std::process::id(),
        client_core::callstate::random_call_id()
    ));
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.account = Some(alice);
    let linked_mailbox = client.device_mailbox("alice", &linked_id).unwrap();
    Linked {
        inner: Arc::new(Mutex::new(s)),
        client,
        asked,
        linked: Mutex::new(linked),
        linked_mailbox,
        alice_key,
        bob_key,
        devices,
        group_id: g.group_id,
    }
}

impl Linked {
    /// Both accounts' devices, as a verified resolve made just now would give them.
    pub(super) fn keep_routes(&self) {
        self.keep_our_route();
        let bob = ResolvedDevices {
            primary_key: self.bob_key.clone(),
            roster_seq: None,
            devices: vec![device(client_core::PRIMARY_DEVICE_ID, &self.bob_key)],
            proven: Vec::new(),
        };
        let update = RosterUpdate::Absent {
            primary_key: self.bob_key.clone(),
            binding_seq: 0,
        };
        self.client.keep_resolve_for_tests("bob", (bob, update));
    }

    /// Our own account's alone.
    pub(super) fn keep_our_route(&self) {
        self.keep_our_route_under("alice", &self.devices);
    }

    /// Our username is `name` now; the old one leads to us still. (Whoever changes it has no
    /// linked device then.)
    pub(super) async fn renamed(&self, name: &str) {
        let phone = &self.devices[..1];
        self.keep_our_route_under("alice", phone);
        self.keep_our_route_under(name, phone);
        let mut s = self.inner.lock().await;
        s.account.as_mut().unwrap().rename(name).unwrap();
        s.history.note_own_rename("alice", name);
    }

    fn keep_our_route_under(&self, name: &str, devices: &[RosterDevice]) {
        let alice = ResolvedDevices {
            primary_key: self.alice_key.clone(),
            roster_seq: Some(1),
            devices: devices.to_vec(),
            proven: Vec::new(),
        };
        let update = RosterUpdate::Verified {
            binding_seq: 0,
            seq: 1,
            primary_key: self.alice_key.clone(),
            devices: devices.to_vec(),
        };
        self.client.keep_resolve_for_tests(name, (alice, update));
    }

    /// A copy sealed to the linked device and queued as a sent message's self-sync copy is
    /// (its jitter, then its drain once the message's own copies are in). Its envelope id.
    async fn queue_a_copy(&self) -> String {
        let copy = {
            let mut s = self.inner.lock().await;
            let contact = contact_for("alice", &self.alice_key);
            let sess = &mut *s;
            let mut sealed = self
                .client
                .prepare_typing_fanout(
                    sess.account.as_mut().unwrap(),
                    &sess.history,
                    &contact,
                    true,
                )
                .unwrap();
            assert_eq!(sealed.len(), 1, "one copy, to the linked device");
            let copy = sealed.remove(0);
            assert_eq!(copy.to.as_str(), self.linked_mailbox);
            let due = now_secs() + client_core::multidevice::self_sync_jitter_secs();
            sess.history.outbox_push(vec![copy.clone()], due);
            sess.persist().unwrap();
            copy
        };
        // What starts it going once it is due, as after a message was sealed.
        spawn_outbox_drain(self.inner.clone(), self.client.clone(), 0);
        copy.msg_id
    }

    /// What has reached the linked device's mailbox so far, in arrival order.
    fn at_linked(&self) -> Vec<serde_json::Value> {
        self.asked
            .posted
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["to"].as_str() == Some(self.linked_mailbox.as_str()))
            .cloned()
            .collect()
    }

    /// Wait (bounded: the queued copy's jitter is at most 8 s) until `n` envelopes reached
    /// the linked device; then open each as it would, in their order. Their ids.
    async fn linked_opens(&self, n: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while self.at_linked().len() < n {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} of {n} reached the linked device",
                self.at_linked().len()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let arrived = self.at_linked();
        assert_eq!(arrived.len(), n, "{arrived:?}");
        let mut linked = self.linked.lock().await;
        for envelope in &arrived {
            let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
            assert!(
                matches!(
                    client_core::decode_frame(&frame, &mut linked),
                    client_core::Decoded::Event { .. }
                ),
                "the linked device opens what reaches it"
            );
        }
        arrived
            .iter()
            .map(|e| e["msg_id"].as_str().unwrap().to_string())
            .collect()
    }
}

/// Reading Bob's message while a sent message's copy still waits out its jitter: the read
/// receipt's copy to our linked device goes after that copy, not straight to the relay.
#[tokio::test]
async fn a_read_receipts_copy_to_our_linked_device_waits_for_the_copy_queued_before_it() {
    let t = linked();
    t.inner.lock().await.history.record_full(
        &t.bob_key,
        Direction::Incoming,
        "m1",
        "hi",
        now_secs(),
        None,
        None,
    );
    let copy = t.queue_a_copy().await;
    t.keep_routes();
    cmd::chat::mark_seen_inner(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    let order = t.linked_opens(2).await;
    assert_eq!(
        order[0], copy,
        "the receipt's copy overtook the queued one: {order:?}"
    );
}

/// With nothing queued for the linked device, a read receipt's copy goes at once (it does
/// not wait for a drain).
#[tokio::test]
async fn with_nothing_queued_a_read_receipts_copy_goes_at_once() {
    let t = linked();
    t.inner.lock().await.history.record_full(
        &t.bob_key,
        Direction::Incoming,
        "m1",
        "hi",
        now_secs(),
        None,
        None,
    );
    t.keep_routes();
    cmd::chat::mark_seen_inner(&t.inner, "bob".into(), t.bob_key.clone())
        .await
        .unwrap();
    assert_eq!(
        t.at_linked().len(),
        1,
        "posted by the time mark_seen returns"
    );
    t.linked_opens(1).await;
}

/// A group message sent while a 1:1 message's copy still waits out its jitter: its copy to
/// our linked device goes after that copy.
#[tokio::test]
async fn a_group_messages_copy_to_our_linked_device_waits_for_the_copy_queued_before_it() {
    let t = linked();
    let copy = t.queue_a_copy().await;
    t.keep_routes();
    cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "to the group".into(), None)
        .await
        .unwrap();
    let order = t.linked_opens(2).await;
    assert_eq!(
        order[0], copy,
        "the group message's copy overtook: {order:?}"
    );
}

/// A group change (here a rename) made while a message's copy still waits: its copy to our
/// linked device goes after that copy.
#[tokio::test]
async fn a_group_changes_copy_to_our_linked_device_waits_for_the_copy_queued_before_it() {
    let t = linked();
    let copy = t.queue_a_copy().await;
    t.keep_routes();
    {
        let mut s = t.inner.lock().await;
        let g = s.history.group(&t.group_id).unwrap();
        let group = group_from_record(&t.group_id, g);
        let sess = &mut *s;
        t.client
            .send_group_rename_multi(
                sess.account.as_mut().unwrap(),
                &mut sess.history,
                &group,
                "renamed",
            )
            .await
            .unwrap();
        sess.persist().unwrap();
    }
    let order = t.linked_opens(2).await;
    assert_eq!(
        order[0], copy,
        "the group change's copy overtook: {order:?}"
    );
}

/// A post to the linked device still waiting out a refusal for rate holds that device's
/// line: a group change's copy, posted while the session lock is held (so it cannot wait in
/// the line itself), is queued behind it and goes after it.
#[tokio::test]
async fn a_group_changes_copy_does_not_overtake_a_post_waiting_in_its_devices_line() {
    use std::sync::atomic::Ordering::SeqCst;
    let t = linked();
    let waiting = {
        let mut s = t.inner.lock().await;
        let contact = contact_for("alice", &t.alice_key);
        let sess = &mut *s;
        t.client
            .prepare_typing_fanout(
                sess.account.as_mut().unwrap(),
                &sess.history,
                &contact,
                true,
            )
            .unwrap()
            .remove(0)
    };
    t.asked.refuse_posts(1);
    let post = {
        let (client, envelope) = (t.client.clone(), waiting.clone());
        tokio::spawn(async move { client.post_envelope_patient(&envelope).await })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while t.asked.refused.load(SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline, "never refused");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        t.client.mailbox_busy(&t.linked_mailbox),
        "the post waits in its line"
    );
    t.keep_routes();
    {
        let mut s = t.inner.lock().await;
        let g = s.history.group(&t.group_id).unwrap();
        let group = group_from_record(&t.group_id, g);
        let sess = &mut *s;
        t.client
            .send_group_rename_multi(
                sess.account.as_mut().unwrap(),
                &mut sess.history,
                &group,
                "renamed",
            )
            .await
            .unwrap();
        sess.persist().unwrap();
    }
    assert!(
        t.inner.lock().await.history.outbox_holds(&t.linked_mailbox),
        "queued behind the waiting post"
    );
    post.await.unwrap().expect("waited out, then posted");
    // The queued copy goes with the next drain.
    drain_outbox(&t.inner, &t.client).await;
    let order = t.linked_opens(2).await;
    assert_eq!(
        order[0], waiting.msg_id,
        "the group change's copy overtook: {order:?}"
    );
}

/// A copy to the linked device queued as a sent message's would be, but due at once and not
/// yet drained (the test drains it). Its envelope id.
async fn queued_due_now(t: &Linked) -> String {
    let mut s = t.inner.lock().await;
    let contact = contact_for("alice", &t.alice_key);
    let sess = &mut *s;
    let copy = t
        .client
        .prepare_typing_fanout(
            sess.account.as_mut().unwrap(),
            &sess.history,
            &contact,
            true,
        )
        .unwrap()
        .remove(0);
    sess.history.outbox_push(vec![copy.clone()], 0);
    copy.msg_id
}

/// A group message whose member's copy waits out a refusal, sent while the outbox holds a
/// copy for the linked device: our copy is held behind that copy until the member's is in
/// — a drain meanwhile posts the copy ahead of it, not ours (none of our devices may show as
/// sent what the group never got).
#[tokio::test]
async fn a_group_messages_queued_copy_waits_for_the_members_copies() {
    use std::sync::atomic::Ordering::SeqCst;
    let t = linked();
    let ahead = queued_due_now(&t).await;
    t.keep_routes();
    t.asked.answer_to(Some((&identity_hash_for("bob"), 429)));
    let sent =
        cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "to the group".into(), None)
            .await
            .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while t.asked.refused.load(SeqCst) == 0 || t.at_linked().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never refused");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The member's copy waits out its refusal; a drain now posts what is due.
    drain_outbox(&t.inner, &t.client).await;
    let early: Vec<String> = t
        .at_linked()
        .iter()
        .map(|e| e["msg_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        early,
        vec![ahead.clone()],
        "ours went before the members' were in"
    );
    t.asked.answer_to(None);
    let out = cmd::queue::outcome(&t.inner, &sent.msg_id, Duration::from_secs(20)).await;
    assert_eq!(out, cmd::queue::Outcome::Out, "waited out, then sent");
    let order = t.linked_opens(2).await;
    assert_eq!(order[0], ahead);
}

/// The same group message, its member's copy never to be taken by the relay: the message
/// fails, our held copy is withdrawn, and the copy ahead of it still goes. (A network that is
/// down fails nothing any more: the message waits.)
#[tokio::test]
async fn a_group_messages_held_copy_is_withdrawn_when_the_members_copies_fail() {
    let t = linked();
    let ahead = queued_due_now(&t).await;
    t.keep_routes();
    t.asked.answer_to(Some((&identity_hash_for("bob"), 400)));
    let sent =
        cmd::groups::send_group_inner(&t.inner, t.group_id.clone(), "to the group".into(), None)
            .await
            .unwrap();
    let out = cmd::queue::outcome(&t.inner, &sent.msg_id, Duration::from_secs(20)).await;
    assert!(matches!(out, cmd::queue::Outcome::Failed(_)), "{out:?}");
    drain_outbox(&t.inner, &t.client).await;
    assert_eq!(t.linked_opens(1).await, vec![ahead]);
    assert!(
        t.inner.lock().await.history.outbox_is_empty(),
        "ours withdrawn"
    );
}

/// A drain pass whose post of a copy fails on the way (the connection lost) posts nothing
/// more to that device in that pass: the next pass posts that copy first, and what was
/// behind it after it.
#[tokio::test]
async fn a_drain_posts_nothing_past_a_copy_that_did_not_get_in() {
    let t = linked();
    let first = queued_due_now(&t).await;
    let second = queued_due_now(&t).await;
    t.asked.drop_posts(1);
    drain_outbox(&t.inner, &t.client).await;
    assert!(t.at_linked().is_empty(), "posted past the copy that failed");
    drain_outbox(&t.inner, &t.client).await;
    assert_eq!(t.linked_opens(2).await, vec![first, second]);
}
