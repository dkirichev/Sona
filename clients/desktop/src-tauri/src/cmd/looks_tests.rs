//! What waits while key transparency is asked about a name (`attr_heal`), through the look
//! itself: a lock in the middle of it, what comes meanwhile, a device of our own that was linked
//! since we last looked.

use std::sync::atomic::Ordering::SeqCst;

use super::queue::queue_tests::until;
use super::security::wipe_local_account;
use super::unlock_steps_tests::locked;
use crate::attr_heal::{quarantine, resolve_attr_and_replay, settle_names};
use crate::call::group_test_mesh::Asked;
use crate::*;
use client_core::history::{Change, RosterDevice};
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

type Found = (ResolvedDevices, RosterUpdate);

/// A verified resolve, `seq` its roster's, of an account with these devices (each signs with
/// `<key>-signs`), the first its primary.
fn roster(seq: u64, devices: &[(&str, &str)]) -> Found {
    let devices: Vec<_> = devices
        .iter()
        .map(|(id, key)| RosterDevice {
            device_id: id.to_string(),
            identity_key: key.to_string(),
            signing_key: format!("{key}-signs"),
        })
        .collect();
    let primary_key = devices[0].identity_key.clone();
    let resolved = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: Some(seq),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq,
        primary_key,
        devices,
    };
    (resolved, update)
}

fn text(device: &str, name: &str, body: &str) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: device.into(),
        sender_username: name.into(),
        msg_id: body.into(),
        body: body.into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    }
}

/// The delivery loop with `event`, but for the look it asks for: whose, if one is to start.
fn comes(s: &mut Session, event: InboundEvent) -> Option<String> {
    match quarantine(s, &event) {
        Some(look) => look,
        None => {
            s.history.apply(&event);
            None
        }
    }
}

fn bodies(s: &Session, peer: &str) -> Vec<String> {
    let shown = s.history.messages(peer).iter().filter(|m| !m.system);
    shown.map(|m| m.body.clone()).collect()
}

/// Bob knows carol with her laptop, which by now calls itself "caz": its first message waits
/// until that name was looked up.
async fn carols_laptop_writes() -> (Arc<Mutex<Session>>, Arc<Client>, Asked) {
    let (inner, bob, asked) = locked("bob");
    let client = {
        let mut s = inner.lock().await;
        s.account = Some(bob);
        s.history.pin_contact("carol", "carol-key", true);
        let carols = roster(0, &[("0", "carol-key"), ("c1", "carol-laptop")]);
        s.history
            .apply_resolved("carol", &carols.0, &carols.1)
            .unwrap();
        let look = comes(&mut s, text("carol-laptop", "caz", "one"));
        assert_eq!(look.as_deref(), Some("caz"));
        s.client.clone().unwrap()
    };
    (inner, client, asked)
}

fn look_at(
    (inner, client): (&Arc<Mutex<Session>>, &Arc<Client>),
    name: &'static str,
) -> tokio::task::JoinHandle<bool> {
    let (inner, client) = (inner.clone(), client.clone());
    tokio::spawn(async move { resolve_attr_and_replay(&inner, &client, name).await })
}

/// Two names on one contact's key, the older never looked up: the next look asks about it too,
/// whoever's it is.
fn two_names_on_daves_key(s: &mut Session) {
    s.history.pin_contact("dave", "dave-key", true);
    s.history.pin_contact("dan", "dave-key", false);
    let dans = roster(0, &[("0", "dave-key"), ("d1", "dave-laptop")]);
    s.history.apply_resolved("dan", &dans.0, &dans.1).unwrap();
}

async fn held(asked: &Asked) {
    until("asked", async || asked.kt_holding.load(SeqCst) > 0).await;
}

/// The vault locks before the relay is asked about a name, or while it is: whatever the answer,
/// what waited for it is there after the unlock.
#[tokio::test]
async fn a_lock_during_a_look_loses_nothing() {
    for asked_already in [false, true] {
        let (inner, client, asked) = carols_laptop_writes().await;
        let hers = || roster(0, &[("0", "carol-key"), ("c1", "carol-laptop")]);
        client.keep_resolve_for_tests("caz", hers());
        let lock = async || {
            let mut s = inner.lock().await;
            let history = std::mem::take(&mut s.history);
            (s.account.take().unwrap(), history)
        };
        let (account, history) = if asked_already {
            two_names_on_daves_key(&mut *inner.lock().await);
            asked.hold_kt_reads(Some("dave"));
            let look = look_at((&inner, &client), "caz");
            held(&asked).await;
            let was = lock().await;
            asked.hold_kt_reads(None);
            look.await.unwrap();
            was
        } else {
            let was = lock().await;
            resolve_attr_and_replay(&inner, &client, "caz").await;
            was
        };
        {
            let mut s = inner.lock().await;
            assert!(s.attr_inflight.is_empty(), "nobody would look again");
            assert!(s.history.messages("carol-key").is_empty());
            s.account = Some(account);
            s.history = history;
        }
        settle_names(&inner, &client).await;
        let s = inner.lock().await;
        assert_eq!(bodies(&s, "carol-key"), ["one"], "{asked_already}");
        assert!(s.history.names_waited_for().is_empty());
    }
}

/// While a look asks about yet another name, the device whose message waits for it writes on:
/// its messages stay in the order they came.
#[tokio::test]
async fn what_comes_during_a_look_stays_behind_what_waits() {
    let (inner, client, asked) = carols_laptop_writes().await;
    two_names_on_daves_key(&mut *inner.lock().await);
    asked.hold_kt_reads(Some("dave"));
    let look = look_at((&inner, &client), "caz");
    held(&asked).await;
    let more = comes(&mut *inner.lock().await, text("carol-laptop", "caz", "two"));
    assert_eq!(more, None, "it is being looked at");
    asked.hold_kt_reads(None);
    look.await.unwrap();
    let s = inner.lock().await;
    assert_eq!(bodies(&s, "carol-key"), ["one", "two"]);
    assert!(s.history.names_waited_for().is_empty() && s.attr_inflight.is_empty());
}

/// Nothing of an account that was wiped is left for the next one, nor is a look for it
/// concluded there.
#[tokio::test]
async fn a_wiped_account_leaves_nothing_to_look_for() {
    let _device = crate::test_device::take().await;
    let (inner, client, asked) = carols_laptop_writes().await;
    asked.hold_kt_reads(Some("caz"));
    let look = look_at((&inner, &client), "caz");
    held(&asked).await;
    {
        let mut s = inner.lock().await;
        let old = s.unlock_seq;
        s.group_look = Some(old);
        s.owed.due.insert("carol-key".into());
        wipe_local_account(&mut s);
        assert!(s.history.names_waited_for().is_empty() && s.attr_inflight.is_empty());
        assert!(s.group_look.is_none() && s.owed.due.is_empty());
        assert_ne!(s.unlock_seq, old, "the old one's steps go on");
        s.account = Some(crate::call::group_test_mesh::account("eve"));
    }
    asked.hold_kt_reads(None);
    look.await.unwrap();
    let s = inner.lock().await;
    assert!(s.history.contacts().is_empty());
    assert!(s.history.messages("carol-key").is_empty());
    assert!(s.attr_inflight.is_empty());
}

const PHONE: (&str, &str) = (client_core::PRIMARY_DEVICE_ID, "our-phone");
const TABLET: &str = "our-tablet";

/// Bob's laptop: his phone linked it, and it knows of those two devices.
async fn bobs_laptop() -> (Arc<Mutex<Session>>, Arc<Client>, Asked, String) {
    let (inner, laptop, asked) = locked("bob");
    let mut s = inner.lock().await;
    let key = laptop.ratchet_ref().identity_key();
    s.account = Some(laptop);
    s.history.set_self_device("b1", false);
    s.history.set_self_primary_key(PHONE.1);
    let ours = roster(0, &[PHONE, ("b1", &key)]);
    s.history.apply_resolved("bob", &ours.0, &ours.1).unwrap();
    s.history.adopt_self(&ours.0);
    s.history.pin_contact("carol", "carol-key", true);
    s.history.pin_contact("dave", "dave-key", true);
    let theirs = text("carol-key", "carol", "theirs");
    s.history.apply(&theirs);
    let client = s.client.clone().unwrap();
    drop(s);
    (inner, client, asked, key)
}

/// What bob does on `device` in his conversation with carol, as his other devices are told.
fn done_on(device: &str) -> Vec<InboundEvent> {
    let (key, peer) = (|| device.to_string(), || "carol-key".to_string());
    let says = |body: &str, after: Option<&str>| InboundEvent::SelfSentText {
        sender_identity_key: key(),
        peer_key: peer(),
        peer_username: "carol".into(),
        msg_id: body.into(),
        body: body.into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
        after: after.map(str::to_string),
    };
    let changes = |change: Change| InboundEvent::SelfChanged {
        sender_identity_key: key(),
        peer_key: peer(),
        change,
        theirs: false,
    };
    vec![
        InboundEvent::SelfReadSeen {
            sender_identity_key: key(),
            peer_key: peer(),
            ids: vec!["theirs".into()],
        },
        says("one", Some("theirs")),
        says("two", Some("one")),
        changes(Change::edit("one", "one, edited")),
        changes(Change::delete("two")),
        InboundEvent::SelfReaction {
            sender_identity_key: key(),
            peer_key: peer(),
            target_msg_id: "one".into(),
            emoji: "👍".into(),
            add: true,
        },
        InboundEvent::SelfMessagePinned {
            sender_identity_key: key(),
            peer_key: peer(),
            msg_id: "one".into(),
            pin: true,
        },
        InboundEvent::SelfTimerUpdate {
            set: None,
            sender_identity_key: key(),
            peer_key: peer(),
            disappearing_secs: Some(3600),
        },
        says("three", Some("one")),
    ]
}

/// Bob links a tablet on his phone and writes on it. His laptop was told nothing of the tablet:
/// it looks at the account's devices once, and has everything, in order.
#[tokio::test]
async fn what_was_done_on_a_device_linked_since_is_here_too() {
    let (inner, client, _asked, key) = bobs_laptop().await;
    {
        let mut s = inner.lock().await;
        let mut looks = done_on(TABLET).into_iter().map(|e| comes(&mut s, e));
        assert_eq!(looks.next().flatten().as_deref(), Some("bob"));
        assert!(looks.all(|look| look.is_none()), "one look is enough");
    }
    let since = roster(1, &[PHONE, ("b1", &key), ("b2", TABLET)]);
    client.keep_resolve_for_tests("bob", since);
    assert!(resolve_attr_and_replay(&inner, &client, "bob").await);
    let mut s = inner.lock().await;
    assert!(s.history.names_waited_for().is_empty() && s.attr_inflight.is_empty());
    assert_eq!(bodies(&s, "carol-key"), ["theirs", "one, edited", "three"]);
    let one = s.history.message("carol-key", "one").unwrap();
    assert!(one.edited && one.pinned && one.direction == Direction::Outgoing);
    assert_eq!(one.reactions.len(), 1);
    assert_eq!(s.history.timer("carol-key"), Some(3600));
    let chips = s.history.messages("carol-key").iter().filter(|m| m.system);
    assert_eq!(chips.count(), 1, "the timer's change is said once");
    // The tablet is known from now on.
    let next = done_on(TABLET).remove(0);
    assert_eq!(quarantine(&mut s, &next), None);
}

/// Somebody else's device says it is bob's: looked at once, dropped, and not looked at again for
/// a while. A contact's is not looked at at all, nor anybody's on the device that links them.
#[tokio::test]
async fn a_device_that_is_not_ours_is_looked_at_once() {
    let (inner, client, _asked, key) = bobs_laptop().await;
    let ours = || roster(0, &[PHONE, ("b1", &key)]);
    let copy = |device: &str| done_on(device).remove(1);
    {
        let mut s = inner.lock().await;
        let look = comes(&mut s, copy("mallory"));
        assert_eq!(look.as_deref(), Some("bob"));
    }
    client.keep_resolve_for_tests("bob", ours());
    resolve_attr_and_replay(&inner, &client, "bob").await;
    let mut s = inner.lock().await;
    for device in ["mallory", "dave-key"] {
        assert_eq!(quarantine(&mut s, &copy(device)), None, "{device}");
        s.history.apply(&copy(device));
    }
    assert!(s.history.names_waited_for().is_empty());
    assert_eq!(bodies(&s, "carol-key"), ["theirs"]);
    s.history.set_self_device(PHONE.0, true);
    assert_eq!(quarantine(&mut s, &copy("eve")), None);
}

/// The relay cannot be asked: the tablet's message waits, and is there with the next look.
#[tokio::test]
async fn a_new_device_of_ours_waits_for_a_relay_that_answers() {
    let (inner, client, asked, key) = bobs_laptop().await;
    let look = comes(&mut *inner.lock().await, done_on(TABLET).remove(1));
    assert_eq!(look.as_deref(), Some("bob"));
    asked.kt_silent.store(true, SeqCst);
    assert!(!resolve_attr_and_replay(&inner, &client, "bob").await);
    {
        let s = inner.lock().await;
        assert_eq!(s.history.waiting_for("bob").count(), 1);
        assert_eq!(bodies(&s, "carol-key"), ["theirs"]);
    }
    asked.kt_silent.store(false, SeqCst);
    let since = roster(1, &[PHONE, ("b1", &key), ("b2", TABLET)]);
    client.keep_resolve_for_tests("bob", since);
    assert!(resolve_attr_and_replay(&inner, &client, "bob").await);
    let s = inner.lock().await;
    assert_eq!(bodies(&s, "carol-key"), ["theirs", "one"]);
    assert!(s.history.names_waited_for().is_empty());
}

/// A device that is linked, and writes, when the relay has just answered for somebody else's:
/// that answer says nothing of it, and it is asked about anew.
#[tokio::test]
async fn an_answer_older_than_a_device_is_not_held_against_it() {
    let (inner, client, asked, key) = bobs_laptop().await;
    comes(&mut *inner.lock().await, done_on("mallory").remove(1));
    two_names_on_daves_key(&mut *inner.lock().await);
    client.keep_resolve_for_tests("bob", roster(0, &[PHONE, ("b1", &key)]));
    asked.hold_kt_reads(Some("dave"));
    let look = look_at((&inner, &client), "bob");
    held(&asked).await;
    comes(&mut *inner.lock().await, done_on(TABLET).remove(1));
    let since = roster(1, &[PHONE, ("b1", &key), ("b2", TABLET)]);
    client.keep_resolve_for_tests("bob", since);
    asked.hold_kt_reads(None);
    look.await.unwrap();
    let s = inner.lock().await;
    assert_eq!(bodies(&s, "carol-key"), ["theirs", "one"]);
    // (The other's waits on: the stand-in had no answer about dave.)
    assert_eq!(s.history.names_waited_for(), ["bob"]);
    let waiting = s.history.waiting_for("bob");
    let waiting: Vec<_> = waiting.map(|w| w.device()).collect();
    assert_eq!(waiting, ["mallory"]);
    assert!(s.attr_inflight.is_empty());
}
