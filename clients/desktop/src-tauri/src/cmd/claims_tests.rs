//! Whose a device is (`client_core::history::claims`), where the app asks: the delivery
//! quarantine and its replay, the unlock, a new contact.

use super::unlock_steps_tests::locked;
use crate::attr_heal::{
    key_is_free, quarantine, replay_resolved, resolve_attr_and_replay, settle_names,
};
use crate::call::group_test_mesh::account;
use crate::*;
use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

fn device(id: &str, key: &str, signer: &str) -> RosterDevice {
    RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: signer.into(),
    }
}

/// A verified resolve of an account with these devices, the first its primary.
fn roster(devices: Vec<RosterDevice>) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = devices[0].identity_key.clone();
    let resolved = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: Some(0),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 0,
        primary_key,
        devices,
    };
    (resolved, update)
}

/// `key` beside a signing key it does not go with (max's), and a phone of max's.
fn mispaired_on(key: &str) -> (ResolvedDevices, RosterUpdate) {
    roster(vec![
        device("0", key, "max-signs"),
        device(&"c0".repeat(16), "max-phone", "max-signs"),
    ])
}

fn text(device: &str, name: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: device.into(),
        sender_username: name.into(),
        msg_id: client_core::callstate::random_call_id(),
        body: body.into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

/// The delivery loop with `event`: held, the name resolved as `found`, and replayed — or
/// applied at once. Returns whether it was held, and the replay's notifications.
fn deliver(
    s: &mut Session,
    event: InboundEvent,
    found: &(ResolvedDevices, RosterUpdate),
) -> (bool, Vec<NotifPlan>) {
    let Some(resolve) = quarantine(s, &event) else {
        s.history.apply(&event);
        return (false, Vec::new());
    };
    let name = resolve.expect("no resolve is in flight");
    s.attr_inflight.remove(&name);
    let events = s.history.take_waiting(&name);
    s.history.apply_resolved(&name, &found.0, &found.1).unwrap();
    let replay = replay_resolved(s, &name, events, Some(&found.0));
    (true, replay.plans)
}

/// The second message of a requester comes from another device, whose roster has a key that goes
/// with carol's account, a verified contact's, or with bob's own: a request of a stranger's, no
/// part of carol's conversation, and no device of bob's.
#[tokio::test]
async fn a_requesters_other_device_is_a_strangers() {
    for own_key in [false, true] {
        let bob = account("bob");
        let me = (
            bob.ratchet_ref().identity_key(),
            bob.ratchet_ref().signing_key(),
        );
        let mut s = Session::default();
        s.history.know_this_device(&me.0, &me.1);
        s.account = Some(bob);
        s.history.pin_contact("carol", "carol-key", true);
        let named = if own_key { me.0.as_str() } else { "carol-key" };
        let found = mispaired_on(named);
        assert!(!deliver(&mut s, text("old-phone", "max", "hello"), &found).0);
        let (held, plans) = deliver(&mut s, text("max-phone", "max", "me again"), &found);
        assert!(held);
        assert!(s.history.messages(named).is_empty());
        let plans = if own_key {
            plans
        } else {
            // Carol's own pair is asked for first (a history that never looked her up).
            assert!(plans.is_empty());
            assert_eq!(s.history.names_to_settle(), ["carol"]);
            let carols = roster(vec![device("0", "carol-key", "carol-signs")]);
            s.history
                .apply_resolved("carol", &carols.0, &carols.1)
                .unwrap();
            let events = s.history.take_waiting("max");
            replay_resolved(&mut s, "max", events, Some(&found.0)).plans
        };
        assert!(s.history.messages(named).is_empty());
        assert!(!s.history.is_own_device("max-phone"));
        assert!(s.history.request_pending_for_key("max-phone"));
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].chat_key, "max-phone");
        let named_on: Vec<String> = s
            .history
            .contacts()
            .into_iter()
            .filter(|(_, pin)| pin.identity_key == "carol-key")
            .map(|(name, _)| name)
            .collect();
        assert_eq!(named_on, ["carol"]);
        assert!(s.history.contact_verified("carol"));
    }
}

/// A ring from a requester's other device, which the resolve finds on their roster: a request,
/// as one from the device that asked would be — every time, not a ring.
#[tokio::test]
async fn a_requesters_ring_from_another_device_is_a_request() {
    let mut s = Session::default();
    s.history.know_this_device("me", "me-signs");
    let theirs = roster(vec![
        device("0", "old-phone", "max-signs"),
        device(&"c0".repeat(16), "max-phone", "max-signs"),
    ]);
    deliver(&mut s, text("old-phone", "max", "hello"), &theirs);
    assert!(s.history.request_pending_for_key("old-phone"));
    let now = now_secs();
    let id = client_core::callstate::random_call_id;
    let ring = InboundEvent::CallOfferedV2 {
        sender_identity_key: "max-phone".into(),
        sender_username: "max".into(),
        call_instance_id: id(),
        offer_id: id(),
        call_id: id(),
        key_b64: "k".into(),
        created_at: now,
        ring_expires_at: now + 30,
        expires_at: now + 30,
        caller_device_id: "c0".repeat(16),
        reply_to_mailbox: "m".into(),
        caps: Default::default(),
        resume_of: String::new(),
    };
    let name = quarantine(&mut s, &ring).unwrap().unwrap();
    let events = s.history.take_waiting(&name);
    s.history
        .apply_resolved(&name, &theirs.0, &theirs.1)
        .unwrap();
    let replay = replay_resolved(&mut s, &name, events, Some(&theirs.0));
    assert!(replay.call_signals.is_empty(), "it rang");
}

/// What a device already placed sent was held only to look up the name it gave: it goes on
/// when the relay cannot say. What nothing places stays held, as ever.
#[tokio::test]
async fn a_name_that_cannot_be_looked_up_holds_nothing_of_a_placed_device() {
    let (inner, bob, _asked) = locked("bob");
    let mut s = inner.lock().await;
    let client = s.client.clone().unwrap();
    s.account = Some(bob);
    s.history.pin_contact("carol", "carol-key", true);
    let carols = roster(vec![
        device("0", "carol-key", "carol-signs"),
        device("c1", "carol-laptop", "laptop-signs"),
    ]);
    s.history
        .apply_resolved("carol", &carols.0, &carols.1)
        .unwrap();
    for event in [
        text("carol-laptop", "caz", "one"),
        text("carol-laptop", "caz", "two"),
        text("nobody-knows", "carol", "three"),
    ] {
        assert!(quarantine(&mut s, &event).is_some());
    }
    drop(s);
    resolve_attr_and_replay(&inner, &client, "caz").await;
    resolve_attr_and_replay(&inner, &client, "carol").await;
    let s = inner.lock().await;
    let shown = s.history.messages("carol-key").iter();
    let shown: Vec<_> = shown.map(|m| m.body.as_str()).collect();
    assert_eq!(shown, ["one", "two"]);
    let held = |name: &str| s.history.waiting_for(name).count();
    assert_eq!((held("caz"), held("carol")), (0, 1));
    // She is filed under the new name once it was found to be hers.
    assert_eq!(s.history.pinned_contact_key("caz"), None);
}

/// Two names on one contact's key (the change was missed) and the old one never looked up: a
/// laptop linked under the new one is neither placed nor taken for a stranger's. What it sends
/// waits, a message after the resolve as well, and is all there once the old name is known.
#[tokio::test]
async fn what_turns_on_a_name_not_looked_up_yet_waits_for_it() {
    let mut s = Session::default();
    s.history.know_this_device("me", "me-signs");
    s.history.pin_contact("carol", "carol-key", true);
    s.history.pin_contact("caz", "carol-key", false);
    let caz = roster(vec![
        device("0", "carol-key", "carol-signs"),
        device("c1", "carol-laptop", "laptop-signs"),
    ]);
    for n in ["one", "two"] {
        assert!(deliver(&mut s, text("carol-laptop", "caz", n), &caz).0);
    }
    assert!(s.history.messages("carol-key").is_empty());
    assert_eq!(s.history.waiting_for("caz").count(), 2);
    let carol = roster(vec![device("0", "carol-key", "carol-signs")]);
    s.history
        .apply_resolved("carol", &carol.0, &carol.1)
        .unwrap();
    // The next one goes behind them, and all of them go on.
    assert!(deliver(&mut s, text("carol-laptop", "caz", "three"), &caz).0);
    let thread = s.history.messages("carol-key");
    let shown: Vec<_> = thread.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(shown, ["one", "two", "three"]);
    assert!(!deliver(&mut s, text("carol-laptop", "caz", "four"), &caz).0);
}

/// An unlock knows this device's own keys, so our devices are those our own roster lists, also
/// in a history that did not have the account's signing key yet.
#[tokio::test]
async fn an_unlock_knows_our_own_devices() {
    let _device = crate::test_device::take().await;
    let (inner, account, _asked) = locked("bob");
    let me = (
        account.ratchet_ref().identity_key(),
        account.ratchet_ref().signing_key(),
    );
    {
        let mut s = inner.lock().await;
        s.prefs.relay_multi_device = Some(true);
        s.account = Some(account);
        // A history without the account's signing key.
        s.history.set_self_primary_key(&me.0);
        let ours = roster(vec![
            device("0", &me.0, &me.1),
            device("b1", "laptop", "laptop-signs"),
        ]);
        let theirs = mispaired_on(&me.0);
        for (name, found) in [("bob", &ours), ("max", &theirs)] {
            s.history.apply_resolved(name, &found.0, &found.1).unwrap();
        }
        assert!(s.history.is_own_device("max-phone"), "the premise");
        s.persist().unwrap();
        let account = s.account.take().unwrap();
        s.history = History::new();
        crate::cmd::setup::finish_unlock(&inner, &mut s, account)
            .await
            .unwrap();
        assert!(s.history.is_own_device("laptop"));
        assert!(!s.history.is_own_device("max-phone"));
    }
}

/// A new name whose key goes with a contact's is refused before anything is pinned; the same
/// contact under a new name is not, nor a key nobody else has.
#[tokio::test]
async fn a_new_contacts_key_is_not_another_contacts() {
    let (client, _asked) = crate::call::test_relay::room_recorder();
    let mut s = Session {
        client: Some(client.clone()),
        ..Session::default()
    };
    s.history.pin_contact("carol", "carol-key", true);
    let carols = roster(vec![device("0", "carol-key", "carol-signs")]);
    let theirs = mispaired_on("carol-key");
    for (name, found) in [("carol", &carols), ("caz", &carols), ("max", &theirs)] {
        s.history.apply_resolved(name, &found.0, &found.1).unwrap();
    }
    let inner = Arc::new(Mutex::new(s));
    let refused = key_is_free(&inner, &client, "max", "carol-key").await;
    assert!(refused.is_err_and(|why| why.contains("carol")));
    assert!(key_is_free(&inner, &client, "caz", "carol-key")
        .await
        .is_ok());
    assert!(key_is_free(&inner, &client, "dave", "dave-key")
        .await
        .is_ok());
}

/// Carol, who once had a laptop, changed her username and told us; a group still lists the old
/// one. Zoe registers it and writes to us. The relay serves carol's last roster under the name
/// for as long as zoe publishes none: that carol's devices are not placed is nothing zoe's
/// messages could wait for. They open a request, as any stranger's do.
#[tokio::test]
async fn a_new_owner_of_an_old_name_opens_a_request() {
    let mut s = Session::default();
    s.history.know_this_device("me", "me-signs");
    s.history.pin_contact("carol", "carol-key", true);
    let carols = roster(vec![device("0", "carol-key", "carol-signs")]);
    s.history
        .apply_resolved("carol", &carols.0, &carols.1)
        .unwrap();
    s.history.apply(&InboundEvent::Renamed {
        sender_identity_key: "carol-key".into(),
        new_username: "caz".into(),
    });
    assert!(s.history.remember_name("caz", &carols.0));
    let ann = account("ann");
    let anns_key = ann.ratchet_ref().identity_key();
    let member = |name: &str, key: &str| client_core::GroupMemberEntry {
        username: name.into(),
        identity_key: key.into(),
    };
    let epoch = client_core::GroupMembershipEpoch::genesis(
        "g1".repeat(16),
        vec![member("ann", &anns_key), member("carol", "carol-key")],
        ann.ratchet_ref().signing_key(),
        anns_key.clone(),
        now_secs(),
        |bytes| ann.ratchet_ref().sign(bytes),
    );
    s.history.adopt_group_epoch(&epoch);
    assert_eq!(s.history.groups().len(), 1);

    let (mut zoes, _) = roster(vec![device("0", "zoe-key", "zoe-signs")]);
    zoes.roster_seq = None;
    let zoes = (zoes, RosterUpdate::Stale);
    let mut told = 0;
    for n in ["hello, zoe here", "are you there?", "hello??"] {
        told += deliver(&mut s, text("zoe-key", "carol", n), &zoes).1.len();
    }
    assert!(
        s.history.names_waited_for().is_empty(),
        "held, and nobody will ask"
    );
    assert_eq!(s.history.names_to_settle(), Vec::<String>::new());
    assert!(s.history.request_pending_for_key("zoe-key"));
    assert_eq!(s.history.messages("zoe-key").len(), 3);
    assert_eq!(told, 1);
    assert!(s.history.messages("carol-key").is_empty());
}

/// What waited for a look at a name when the app locked is looked at by the next unlock, also
/// if the names it turned on are all known by then.
#[tokio::test]
async fn what_waited_through_a_lock_goes_on_at_the_unlock() {
    let (inner, bob, _asked) = locked("bob");
    let client = {
        let mut s = inner.lock().await;
        s.account = Some(bob);
        s.history.pin_contact("carol", "carol-key", true);
        let carols = roster(vec![
            device("0", "carol-key", "carol-signs"),
            device("c1", "carol-laptop", "laptop-signs"),
        ]);
        s.history
            .apply_resolved("carol", &carols.0, &carols.1)
            .unwrap();
        s.history
            .wait_for("carol", &text("carol-laptop", "carol", "one"), now_secs());
        s.client.clone().unwrap()
    };
    settle_names(&inner, &client).await;
    let s = inner.lock().await;
    assert!(s.history.names_waited_for().is_empty(), "nobody looked");
    assert_eq!(s.history.messages("carol-key").len(), 1);
}
