//! A group event from a device nobody has placed yet: the look it starts (`group_look`), and
//! who a contact or a requester is once their name was looked up. The relay is a stand-in; key
//! transparency's answers are kept for it as verified ones would be.

use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};
use client_core::InboundEvent;

use super::own_order_tests::{device, linked, Linked};
use crate::call::test_relay::Net;
use crate::*;

async fn until(what: &str, mut is: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while !is().await {
        assert!(tokio::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn answer(seq: u64, devices: Vec<RosterDevice>) -> (ResolvedDevices, RosterUpdate) {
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

/// Bob on his primary device and `laptop`.
fn bob_with_a_laptop(t: &Linked) -> (ResolvedDevices, RosterUpdate) {
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    answer(1, vec![primary, device(&"b1".repeat(16), "bobs-laptop")])
}

fn from_the_laptop(t: &Linked, id: &str) -> InboundEvent {
    InboundEvent::GroupMessage {
        sender_identity_key: "bobs-laptop".into(),
        group_id: t.group_id.clone(),
        msg_id: id.into(),
        body: id.into(),
        sent_at: now_secs(),
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    }
}

/// As the delivery loop does with an event.
async fn arrives(t: &Linked, event: &InboundEvent) {
    let mut s = t.inner.lock().await;
    s.history.apply(event);
    crate::group_look::kick(&t.inner, &t.client, &mut s);
}

async fn shown(t: &Linked) -> Vec<(String, String)> {
    let s = t.inner.lock().await;
    let messages = &s.history.group(&t.group_id).unwrap().messages;
    messages
        .iter()
        .map(|m| (m.sender.clone().unwrap_or_default(), m.body.clone()))
        .collect()
}

#[tokio::test]
async fn what_a_members_new_device_wrote_is_shown_by_itself() {
    let t = linked();
    t.keep_our_route();
    t.client
        .keep_resolve_for_tests("bob", bob_with_a_laptop(&t));
    arrives(&t, &from_the_laptop(&t, "one")).await;
    until("shown", async || !shown(&t).await.is_empty()).await;
    assert_eq!(shown(&t).await, [(t.bob_key.clone(), "one".to_string())]);
    until("nobody looks any more", async || {
        t.inner.lock().await.group_look.is_none()
    })
    .await;
    // What was shown is on the disk.
    let s = t.inner.lock().await;
    let sealed = std::fs::read(s.history_path()).unwrap();
    let kept = History::open(&s.account.as_ref().unwrap().data_key(), &sealed);
    assert!(kept.group_message(&t.group_id, "one").is_some());
}

/// With the network gone nothing is concluded: it is looked for again when it is back.
#[tokio::test]
async fn a_look_made_offline_is_made_again() {
    let t = linked();
    t.asked.set_net(Net::Down);
    t.keep_our_route();
    t.client
        .keep_resolve_for_tests("bob", bob_with_a_laptop(&t));
    arrives(&t, &from_the_laptop(&t, "one")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(shown(&t).await, []);
    assert!(t.inner.lock().await.group_look.is_some());
    t.asked.set_net(Net::Up);
    until("shown", async || !shown(&t).await.is_empty()).await;
}

/// Locked while it was being looked for: the old task stops, and the next unlock's finds it.
#[tokio::test]
async fn an_unlock_takes_up_what_was_being_looked_for() {
    let t = linked();
    t.asked.set_net(Net::Down);
    t.keep_our_route();
    t.client
        .keep_resolve_for_tests("bob", bob_with_a_laptop(&t));
    arrives(&t, &from_the_laptop(&t, "one")).await;
    {
        let mut s = t.inner.lock().await;
        // What a restart finds: the looks made are not kept.
        let kept = serde_json::to_value(&s.history).unwrap();
        s.history = serde_json::from_value(kept).unwrap();
        s.unlock_seq += 1;
    }
    t.asked.set_net(Net::Up);
    crate::attr_heal::settle_names(&t.inner, &t.client).await;
    until("shown", async || !shown(&t).await.is_empty()).await;
}

/// The notification names the member, whichever of their devices wrote, contact or not.
#[tokio::test]
async fn a_group_notification_names_the_member() {
    let t = linked();
    let mut s = t.inner.lock().await;
    let bob = bob_with_a_laptop(&t);
    s.history.apply_resolved("bob", &bob.0, &bob.1).unwrap();
    let event = from_the_laptop(&t, "one");
    s.history.apply(&event);
    let title = |s: &Session| {
        notif_for_event(&s.history, &event, "sender", "alice")
            .unwrap()
            .title
    };
    let ends = |s: &Session, name: &str| title(s).ends_with(&format!("· {name}"));
    assert!(ends(&s, "bob"), "{}", title(&s));
    s.history
        .with_contact_mut("bob", |pin| pin.nickname = Some("Bobby".into()));
    assert!(ends(&s, "Bobby"), "{}", title(&s));
    s.history.remove_contact("bob");
    assert!(ends(&s, "bob"), "{}", title(&s));
    // What we wrote ourselves, on another device of ours, is no news.
    let ours = InboundEvent::GroupMessage {
        sender_identity_key: t.devices[1].identity_key.clone(),
        group_id: t.group_id.clone(),
        msg_id: "ours".into(),
        body: "ours".into(),
        sent_at: now_secs(),
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        epoch: None,
        sticker: None,
    };
    s.history.know_this_device(&t.alice_key, "alice-signs");
    s.history.apply(&ours);
    assert!(s.history.group_message(&t.group_id, "ours").is_some());
    assert!(notif_for_event(&s.history, &ours, "sender", "alice").is_none());
}

/// A contact says they go by a new name now. They are filed under it once it is theirs: until
/// then the name is free for whoever it belongs to.
#[tokio::test]
async fn a_contact_is_filed_under_a_new_name_once_it_is_theirs() {
    let t = linked();
    t.keep_our_route();
    let (inner, client) = (&t.inner, &t.client);
    let names = async || {
        let mut names: Vec<String> = inner
            .lock()
            .await
            .history
            .contacts()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        names
    };
    let renamed = |name: &str| InboundEvent::Renamed {
        sender_identity_key: t.bob_key.clone(),
        new_username: name.into(),
    };
    let writes = |name: &str| InboundEvent::Message {
        sender_identity_key: t.bob_key.clone(),
        sender_username: name.into(),
        msg_id: format!("as {name}"),
        body: format!("as {name}"),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    };
    // Not registered, or somebody else's: he stays bob, and what he writes is in his thread.
    for event in [renamed("zoe"), writes("zoe")] {
        let mut s = inner.lock().await;
        s.history.apply(&event);
        let names = s.history.names_to_remember();
        crate::attr_heal::file_renamed(inner, client, names);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(names().await, ["bob"]);
    {
        let s = inner.lock().await;
        let thread = s.history.messages(&t.bob_key);
        assert_eq!(thread.last().unwrap().body, "as zoe");
    }
    // His.
    inner.lock().await.history.apply(&renamed("robert"));
    let row = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    let bob = answer(0, vec![row]);
    let mut s = inner.lock().await;
    assert_eq!(s.history.names_to_remember(), ["robert"]);
    assert!(s.history.remember_name("robert", &bob.0));
    drop(s);
    assert_eq!(names().await, ["robert"]);
}

/// A blocked contact's other device is blocked too.
#[tokio::test]
async fn a_blocked_contacts_other_device_is_blocked() {
    let t = linked();
    let mut s = t.inner.lock().await;
    let bob = bob_with_a_laptop(&t);
    s.history.apply_resolved("bob", &bob.0, &bob.1).unwrap();
    assert!(!s.history.peer_blocked("bobs-laptop"));
    s.history.with_contact_mut("bob", |pin| pin.blocked = true);
    assert!(s.history.peer_blocked("bobs-laptop") && s.history.peer_blocked(&t.bob_key));
    assert!(!s.history.key_blocked("bobs-laptop"));
    assert!(!s.history.peer_blocked("somebody"));
}

/// Accepting a request asks whose device it came from; without an answer it is accepted as it
/// came, and the chat opens.
#[tokio::test]
async fn a_request_is_accepted_also_when_nobody_can_say_whose_device_it_came_from() {
    for net in [Net::Up, Net::Down] {
        let t = linked();
        t.asked.set_net(net);
        t.inner.lock().await.history.apply(&InboundEvent::Message {
            sender_identity_key: "daves-laptop".into(),
            sender_username: "dave".into(),
            msg_id: "hi".into(),
            body: "hi".into(),
            sent_at: now_secs(),
            reply: None,
            expire_secs: None,
            forwarded: false,
            sticker: None,
        });
        let peer = cmd::requests::accept_inner(&t.inner, "daves-laptop").await;
        assert_eq!(peer.as_deref(), Ok("daves-laptop"));
        let s = t.inner.lock().await;
        assert_eq!(s.history.pinned_contact_key("dave"), Some("daves-laptop"));
        assert_eq!(s.history.request_count(), 0);
        drop(s);
        let again = cmd::requests::accept_inner(&t.inner, "daves-laptop").await;
        assert!(again.is_err());
    }
}

/// Bob's account has another key by now, and whether he handed it on himself is not known yet:
/// everything he sends waits for that, also what comes while it is being asked and while the relay
/// cannot be. Then it is all in his conversation, in order.
#[tokio::test]
async fn nothing_of_a_contact_who_moved_is_lost_while_it_is_asked() {
    let t = linked();
    let writes = |id: &str| InboundEvent::Message {
        sender_identity_key: "bobs-laptop".into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
        body: id.into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    };
    let old = device(&"b0".repeat(16), &t.bob_key);
    let now = device(client_core::PRIMARY_DEVICE_ID, "bobs-laptop");
    let signed = |mut d: RosterDevice| {
        d.signing_key = format!("{}-signs", d.identity_key);
        d
    };
    let moved = answer(1, vec![signed(now), signed(old)]);
    t.asked.set_net(Net::Down);
    {
        let mut s = t.inner.lock().await;
        s.history.apply_resolved("bob", &moved.0, &moved.1).unwrap();
        for id in ["one", "two"] {
            assert!(crate::attr_heal::quarantine(&mut s, &writes(id)).is_some());
        }
    }
    crate::attr_heal::resolve_attr_and_replay(&t.inner, &t.client, "bob").await;
    let mut s = t.inner.lock().await;
    assert_eq!(s.history.waiting_for("bob").count(), 2);
    assert!(crate::attr_heal::quarantine(&mut s, &writes("three")).is_some());
    let change = s.history.parted_contact("bob").unwrap();
    s.history.note_handed_on(&change.from, &change.to);
    drop(s);
    crate::attr_heal::resolve_attr_and_replay(&t.inner, &t.client, "bob").await;
    let s = t.inner.lock().await;
    let shown = s.history.messages(&t.bob_key).iter();
    let shown: Vec<_> = shown.map(|m| m.body.as_str()).collect();
    assert_eq!(shown, ["one", "two", "three"]);
}

/// A new timer is said in the group's thread if it counts: not the one that a later one, set here,
/// had replaced before it arrived.
#[tokio::test]
async fn a_timer_that_does_not_count_is_not_said_in_the_thread() {
    let t = linked();
    let group = t.group_id.as_str();
    let mut s = t.inner.lock().await;
    let history = &mut s.history;
    history.set_group_timer(group, Some(60));
    let news = client_core::history::GroupNews::Timer { secs: Some(60) };
    assert!(history.tell_group(group, news, now_secs()));
    let now = now_secs() * 1000;
    let hour = 3_600_000;
    // (Without a time, as v0.1.75 says it, it counts as it arrives.)
    let told = [
        (Some(now - hour), 100, 0),
        (Some(now - hour), 60, 0),
        (Some(now + hour), 200, 1),
        (Some(now), 300, 1),
        (None, 400, 2),
    ];
    for (at, secs, said) in told {
        let event = InboundEvent::GroupTimerUpdate {
            sender_identity_key: t.bob_key.clone(),
            group_id: group.into(),
            disappearing_secs: Some(secs),
            at,
        };
        history.apply(&event);
        crate::group_look::timer_chip(history, &event);
        let g = history.group(group).unwrap();
        let lines = g.messages.iter().filter(|m| m.system).count();
        assert_eq!(lines, said, "{at:?}");
    }
    let g = history.group(group).unwrap();
    assert_eq!(g.disappearing_secs, Some(400));
}
