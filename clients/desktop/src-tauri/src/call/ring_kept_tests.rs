//! A ring whose process ends while it rings: what the next process makes of it.
//!
//! Real handlers and real sealing on both ends (`group_test_mesh`): one side calls, the other
//! rings, and its process is replaced by one that has only what was written to disk.

use std::time::Duration;

use client_core::callstate::{
    random_call_id, CallTerminalReason, CALL_RING_TIMEOUT_SECS, CALL_SIGNAL_TTL_SECS,
};
use client_core::callstore::{CallStore, PendingRing};

use super::group_test_mesh::{real_pair, Device, Pair};
use super::ring_kept::{settle, up};
use super::ring_out_tests::{chips, deliver_controls, place_call, place_call_by};
use super::self_signal::handle_self_call_terminal;
use crate::*;

const SIBLING: &str = "sibling-key";
const MISSED: [&str; 1] = ["📞 Missed call"];

struct Rung {
    pair: Pair,
    offer: client_core::Envelope,
}

/// The pair's owner calls and the peer rings, for `ring_left` seconds. `linked`: the peer has
/// a second device.
async fn rung(ring_left: u64, linked: bool) -> Rung {
    called(ring_left, linked).await.ringing().await
}

/// [`rung`], the offer still on its way.
async fn called(ring_left: u64, linked: bool) -> Rung {
    let pair = real_pair();
    let (offer, _, _) = place_call(&pair, ring_left).await;
    let callee = &pair.peer;
    {
        let mut s = callee.inner.lock().await;
        load_call_store(&mut s);
        s.history.set_self_primary_key(&callee.key);
        if linked {
            let device = |id: &str, key: &str| client_core::history::RosterDevice {
                device_id: id.into(),
                identity_key: key.into(),
                signing_key: String::new(),
            };
            s.multi_device = true;
            let devices = vec![
                device(client_core::PRIMARY_DEVICE_ID, &callee.key),
                device(&"aa".repeat(16), SIBLING),
            ];
            s.history
                .pin_roster(pair.peer_name, 1, 1, &callee.key, devices)
                .unwrap();
        }
    }
    Rung { pair, offer }
}

/// The process ends, and the next one opens the vault: calls are as the store on disk says.
async fn restart(device: &Device) {
    let mut s = device.inner.lock().await;
    s.incoming = None;
    s.group_incoming = None;
    s.claiming = None;
    s.call_store = CallStore::default();
    load_call_store(&mut s);
    settle(&device.inner, &s);
}

impl Rung {
    /// The offer arrives, and the callee rings.
    async fn ringing(self) -> Rung {
        let callee = &self.pair.peer;
        let event = callee.open(&self.offer).await.expect("the offer opens");
        handle_call_signal(&callee.inner, &callee.client, event).await;
        assert!(callee.inner.lock().await.incoming.is_some(), "it rings");
        self
    }

    /// The call as the caller has it.
    async fn ids(&self) -> (String, String) {
        let s = self.pair.owner.inner.lock().await;
        let call = s.call.as_ref().expect("the caller rings");
        (call.call_instance_id.clone(), call.offer_id.clone())
    }

    async fn missed(&self) -> Vec<String> {
        chips(&self.pair.peer, &self.pair.owner).await
    }

    async fn waits(&self) -> bool {
        let s = self.pair.peer.inner.lock().await;
        !s.call_store.kept.is_empty()
    }

    async fn sibling_says(&self, reason: CallTerminalReason) {
        let (call_instance_id, offer_id) = self.ids().await;
        let event = InboundEvent::SelfCallTerminalV2 {
            sender_identity_key: SIBLING.into(),
            call_instance_id,
            offer_id,
            reason,
            actor_device_id: "aa".repeat(16),
            expires_at: now_secs() + CALL_SIGNAL_TTL_SECS,
        };
        handle_self_call_terminal(&self.pair.peer.inner, event).await;
    }
}

/// The same in the process the account was created or linked in: no unlock has been there.
#[tokio::test]
async fn a_ring_lost_with_the_process_the_account_began_in_is_missed_too() {
    let _device = crate::test_device::share().await;
    let r = called(CALL_RING_TIMEOUT_SECS, false).await;
    {
        let mut s = r.pair.peer.inner.lock().await;
        s.call_store = CallStore::default();
        let account = s.account.take().unwrap();
        let history = std::mem::replace(&mut s.history, History::new());
        cmd::setup::begin_here(&mut s, account, history);
    }
    let r = r.ringing().await;
    restart(&r.pair.peer).await;
    assert!(r.waits().await, "nothing was written down");
    call_hangup_inner(&r.pair.owner.inner).await.unwrap();
    deliver_controls(&r.pair.owner, &r.pair.peer).await;
    assert_eq!(r.missed().await, MISSED);
}

/// The caller gives up: a missed call, in the thread and as a notification, once — also over
/// another restart. Not before: the call can still be answered elsewhere.
#[tokio::test]
async fn a_ring_lost_with_its_process_is_missed_when_the_caller_gives_up() {
    let _device = crate::test_device::share().await;
    let r = rung(CALL_RING_TIMEOUT_SECS, false).await;
    let ring_handle = {
        let s = r.pair.peer.inner.lock().await;
        s.incoming.as_ref().unwrap().ring_handle.clone()
    };
    restart(&r.pair.peer).await;
    assert!(r.missed().await.is_empty(), "missed while it still rings");
    restart(&r.pair.peer).await;
    assert!(r.waits().await, "forgotten by the second restart");
    call_hangup_inner(&r.pair.owner.inner).await.unwrap();
    assert_eq!(
        deliver_controls(&r.pair.owner, &r.pair.peer).await,
        vec![CallTerminalReason::CallerCancelled]
    );
    assert_eq!(r.missed().await, MISSED);
    let posted = format!("missed {ring_handle}: {}", r.pair.owner_name);
    assert!(notifier::cancelled::contains(&posted), "{posted}");
    restart(&r.pair.peer).await;
    assert!(!r.waits().await);
    assert_eq!(r.missed().await, MISSED);
}

/// Nobody says anything: missed when the ring's time is up.
#[tokio::test]
async fn a_ring_lost_with_its_process_is_missed_when_it_runs_out() {
    let _device = crate::test_device::share().await;
    let r = rung(2, false).await;
    restart(&r.pair.peer).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while r.missed().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never missed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(r.missed().await, MISSED);
}

/// Answered or declined on another of our devices: nothing was missed.
#[tokio::test]
async fn a_ring_lost_with_its_process_and_taken_elsewhere_is_not_missed() {
    let _device = crate::test_device::share().await;
    for reason in [
        CallTerminalReason::AnsweredElsewhere,
        CallTerminalReason::DeclinedElsewhere,
    ] {
        let r = rung(CALL_RING_TIMEOUT_SECS, true).await;
        restart(&r.pair.peer).await;
        assert!(r.waits().await);
        r.sibling_says(reason).await;
        assert!(!r.waits().await, "{reason:?}");
        assert!(r.missed().await.is_empty(), "{reason:?}");
    }
}

/// A ring that ended before the process did — answered, declined or cancelled here — is not
/// found by the next one.
#[tokio::test]
async fn a_ring_that_ended_first_leaves_nothing_to_settle() {
    let _device = crate::test_device::share().await;
    let r = rung(CALL_RING_TIMEOUT_SECS, false).await;
    call_accept_inner(&r.pair.peer.inner).await.unwrap();
    restart(&r.pair.peer).await;
    assert!(!r.waits().await, "answered");

    let r = rung(CALL_RING_TIMEOUT_SECS, false).await;
    call_decline_inner(&r.pair.peer.inner).await.unwrap();
    restart(&r.pair.peer).await;
    assert!(!r.waits().await, "declined");

    // Over, and the ring not yet taken down: what is written at that moment says so.
    let r = rung(CALL_RING_TIMEOUT_SECS, true).await;
    {
        let mut s = r.pair.peer.inner.lock().await;
        let (call, offer) = {
            let o = s.incoming.as_ref().unwrap();
            (o.call_instance_id.clone(), o.offer_id.clone())
        };
        record_call_terminal(&mut s, &call, &offer, CallTerminalReason::AnsweredElsewhere);
        assert!(up(&s).is_none());
    }
    restart(&r.pair.peer).await;
    assert!(!r.waits().await, "taken elsewhere");
    assert!(r.missed().await.is_empty());
}

/// A group's ring, too: missed when its starter gives up, in the group it rang in.
#[tokio::test]
async fn a_groups_ring_lost_with_its_process_is_missed() {
    use super::group_test_mesh::{device, group, terminal, ticket, BOB};
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    load_call_store(&mut *bob.inner.lock().await);
    bob.rung(&g, &ticket()).await;
    restart(&bob).await;
    let lines = |s: &Session| -> Vec<String> {
        let group = s.history.group(&g.group_id).expect("the group");
        let lines = group.messages.iter().filter(|m| m.body.starts_with("📞"));
        lines.map(|m| m.body.clone()).collect()
    };
    assert!(lines(&*bob.inner.lock().await).is_empty());
    let over = terminal(&g, &g.alice_key, CallTerminalReason::CallerCancelled);
    handle_call_signal(&bob.inner, &bob.client, over).await;
    assert_eq!(
        lines(&*bob.inner.lock().await),
        ["📞 Missed group call from alice"]
    );
}

/// The group's ring comes again when another member joins: then it is this process's ring, and
/// has one ending, not two.
#[tokio::test]
async fn a_groups_ring_that_comes_again_is_written_down_once() {
    use super::group_test_mesh::{device, group, offer, terminal, ticket, BOB, CAROL};
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    load_call_store(&mut *bob.inner.lock().await);
    bob.rung(&g, &ticket()).await;
    restart(&bob).await;
    assert_eq!(bob.inner.lock().await.call_store.kept.len(), 1);
    bob.deliver(offer(&g.group_id, &g.ring, "carol", CAROL, &ticket()))
        .await;
    {
        let s = bob.inner.lock().await;
        assert!(s.group_incoming.is_some(), "rung again");
        assert!(s.call_store.kept.is_empty(), "and still waited for");
    }
    let over = terminal(&g, &g.alice_key, CallTerminalReason::CallerCancelled);
    handle_call_signal(&bob.inner, &bob.client, over).await;
    let s = bob.inner.lock().await;
    let group = s.history.group(&g.group_id).expect("the group");
    let lines = group.messages.iter().filter(|m| m.body.starts_with("📞"));
    assert_eq!(lines.count(), 1);
}

/// A capsule announced the ring before the offer came, and the store was written in between:
/// the ring is on disk all the same.
#[tokio::test]
async fn a_ring_a_capsule_announced_is_kept_too() {
    let _device = crate::test_device::share().await;
    let r = called(CALL_RING_TIMEOUT_SECS, false).await;
    let (call_instance_id, offer_id) = r.ids().await;
    {
        let mut s = r.pair.peer.inner.lock().await;
        let now = now_secs();
        let ends = now + CALL_RING_TIMEOUT_SECS;
        with_call_store(&mut s, |store| {
            let registry = &mut store.registry;
            registry.receive_offer(&call_instance_id, &offer_id, now, ends, now, 3600);
            store.rings.push_back(PendingRing {
                call_instance_id,
                offer_id,
                ring_handle: random_call_id(),
                from: r.pair.owner_name.into(),
                display_name: r.pair.owner_name.into(),
                video: false,
                group: false,
                caller_device_id: client_core::PRIMARY_DEVICE_ID.into(),
                reply_to_mailbox: "b".repeat(64),
                reply_call_mailbox: String::new(),
                reply_call_key: String::new(),
                created_at: now,
                ring_expires_at: ends,
                presented_as: None,
            });
        });
    }
    let r = r.ringing().await;
    restart(&r.pair.peer).await;
    assert!(r.waits().await);
}

/// The caller gave up while the vault was closed, and the locked device was told: missed, as
/// soon as the vault opens.
#[tokio::test]
async fn a_ring_given_up_while_locked_is_missed_at_the_unlock() {
    let _device = crate::test_device::share().await;
    let r = rung(CALL_RING_TIMEOUT_SECS, true).await;
    let (call, offer) = r.ids().await;
    {
        // The next process, its vault closed: the store as it is on disk, and the terminal.
        let mut s = r.pair.peer.inner.lock().await;
        s.incoming = None;
        s.call_store = CallStore::default();
        load_call_store(&mut s);
        let gave_up = CallTerminalReason::CallerCancelled;
        with_call_store(&mut s, |store| {
            store.record_terminal(&call, &offer, gave_up, now_secs(), 3600)
        });
    }
    restart(&r.pair.peer).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while r.missed().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never missed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(r.missed().await, MISSED);
}

/// With another device that may have taken it, and no way to have been told: the line says that
/// a call came in, not that it was missed, and nothing is posted.
#[tokio::test]
async fn a_ring_whose_outcome_cannot_be_known_is_not_called_missed() {
    let _device = crate::test_device::share().await;
    let r = rung(1, true).await;
    restart(&r.pair.peer).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while r.missed().await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never written down");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(r.missed().await, ["📞 Incoming call"]);
}

/// They gave their call up for ours to them, which crossed it and now rings there: a call we did
/// not miss.
#[tokio::test]
async fn a_ring_lost_with_its_process_and_given_up_for_our_own_call_is_not_missed() {
    let _device = crate::test_device::share().await;
    let r = rung(CALL_RING_TIMEOUT_SECS, false).await;
    let (us, them) = (&r.pair.peer, &r.pair.owner);
    restart(us).await;
    assert!(r.waits().await);
    let to = (them, r.pair.owner_name);
    let (offer, _, _) = place_call_by(us, to, CALL_RING_TIMEOUT_SECS).await;
    let mut event = them.open(&offer).await.expect("the offer opens");
    if let InboundEvent::CallOfferedV2 { caps, .. } = &mut event {
        caps.clear(); // so theirs goes, whoever has the smaller key
    }
    handle_call_signal(&them.inner, &them.client, event).await;
    assert!(them.inner.lock().await.incoming.is_some(), "ours rings");
    assert_eq!(
        deliver_controls(them, us).await,
        [CallTerminalReason::Busy],
        "theirs is withdrawn"
    );
    assert!(!r.waits().await);
    assert!(r.missed().await.is_empty());
    assert!(us.inner.lock().await.call.is_some(), "and ours goes on");
}

/// They called from a linked device: the line goes where everything of theirs is.
#[tokio::test]
async fn a_ring_lost_with_its_process_is_written_down_with_the_person_who_called() {
    let _device = crate::test_device::share().await;
    let r = rung(2, false).await;
    restart(&r.pair.peer).await;
    let device = |id: &str, key: &str| client_core::history::RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: String::new(),
    };
    let (at, caller) = (&r.pair.peer, &r.pair.owner);
    let primary = "their primary device";
    let devices = vec![
        device(client_core::PRIMARY_DEVICE_ID, primary),
        device(&"bb".repeat(16), &caller.key),
    ];
    {
        let mut s = at.inner.lock().await;
        s.history.remove_contact(r.pair.owner_name);
        s.history
            .pin_roster(r.pair.owner_name, 1, 1, primary, devices)
            .unwrap();
        assert_eq!(s.history.attribute_device(&caller.key), primary);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while r.waits().await {
        assert!(tokio::time::Instant::now() < deadline, "never missed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let s = at.inner.lock().await;
    let lines: Vec<_> = s
        .history
        .messages(primary)
        .iter()
        .map(|m| &m.body)
        .collect();
    assert_eq!(lines, MISSED);
    assert!(s.history.messages(&caller.key).is_empty());
}
