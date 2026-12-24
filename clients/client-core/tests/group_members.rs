//! Whom a message to a group goes to, against the real relay: a group lists its members by
//! username and key, and a username can change hands (`multidevice::members`).

use axum::response::IntoResponse as _;
use client_core::history::{Change, WhyLeftOut};
use client_core::{
    Client, Group, GroupMemberEntry, GroupMembershipEpoch, History, InboundEvent, Reuse,
};
use crypto_core::{create_account_with_username, Account};
use kt_log::KtEntry;
use server::{app, AppState};

const PASSWORD: &str = "A-Password-of-123!";

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn key(a: &Account) -> String {
    a.ratchet_ref().identity_key()
}

fn account(name: &str) -> Account {
    create_account_with_username(name, PASSWORD).unwrap().0
}

/// A relay where a username that was given up can be registered again at once. `older`: one
/// that does not answer how a name got from one key to another.
async fn relay(older: bool) -> Client {
    relay_with_state(older, 0).await.0
}

/// With its state; its answers about a name's way from one key to another leave out what came
/// before the binding `first`.
async fn relay_with_state(older: bool, first: u64) -> (Client, AppState) {
    let state = AppState::new(server::Config {
        release_grace_secs: 0,
        ..server::Config::default()
    });
    let mut app = app(state.clone());
    if older {
        app = app.layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                if request.uri().path().starts_with("/v1/kt/chain/") {
                    return axum::http::StatusCode::NOT_FOUND.into_response();
                }
                next.run(request).await
            },
        ));
    }
    if first > 0 {
        app = app.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let chain = request.uri().path().starts_with("/v1/kt/chain/");
                let answer = next.run(request).await;
                if !chain {
                    return answer;
                }
                let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
                let mut served: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
                let entries = served["entries"].as_array_mut().unwrap();
                entries.retain(|entry| entry["seq"].as_u64() >= Some(first));
                axum::Json(served).into_response()
            },
        ));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned);
    (client, state)
}

async fn registered(client: &Client, name: &str) -> Account {
    let mut a = account(name);
    client.register(&mut a, 20).await.unwrap();
    a
}

/// A group of `members` as each of them has it, and one member's history with it.
fn group_of(members: &[(&str, &Account)], me: &Account) -> (Group, History) {
    let admin = members[0].1;
    let entries = members
        .iter()
        .map(|(username, account)| GroupMemberEntry {
            username: (*username).into(),
            identity_key: key(account),
        })
        .collect();
    let epoch = GroupMembershipEpoch::genesis(
        "g".into(),
        entries,
        admin.ratchet_ref().signing_key(),
        key(admin),
        now(),
        |p| admin.ratchet_ref().sign(p),
    );
    let mut h = History::new();
    h.know_this_device(&key(me), &me.ratchet_ref().signing_key());
    h.adopt_group_epoch(&epoch);
    let group = Group {
        id: "g".into(),
        name: "walks".into(),
        members: h.group("g").unwrap().members.clone(),
    };
    (group, h)
}

fn group_texts(events: &[InboundEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            InboundEvent::GroupMessage { body, .. } => Some(body.clone()),
            _ => None,
        })
        .collect()
}

fn system_lines(h: &History) -> Vec<String> {
    let messages = &h.group("g").unwrap().messages;
    let lines = messages.iter().filter(|m| m.system);
    lines.map(|m| m.body.clone()).collect()
}

/// carol gives her username up and zoe registers it. Bob's messages to the group that still
/// lists carol under it go to dave and not to zoe, and his thread says why, once.
#[tokio::test]
async fn a_username_with_a_new_owner_gets_none_of_the_groups_messages() {
    let client = relay(false).await;
    let mut bob = registered(&client, "bob").await;
    let mut carol = registered(&client, "carol").await;
    let mut dave = registered(&client, "dave").await;
    let members = [("bob", &bob), ("carol", &carol), ("dave", &dave)];
    let (group, mut bobs) = group_of(&members, &bob);

    client
        .send_group_multi(&mut bob, &mut bobs, &group, "one", None, false)
        .await
        .unwrap();
    assert_eq!(
        group_texts(&client.fetch_inbox(&mut carol).await.unwrap()),
        ["one"]
    );

    // The name is still hers while nobody else has it.
    carol.rename("caz").unwrap();
    client.register(&mut carol, 5).await.unwrap();
    client.release_username(&carol, "carol").await.unwrap();
    client
        .send_group_multi(&mut bob, &mut bobs, &group, "two", None, false)
        .await
        .unwrap();
    assert_eq!(system_lines(&bobs), Vec::<String>::new());

    let mut zoe = registered(&client, "carol").await;
    for body in ["three", "four"] {
        client
            .send_group_multi(&mut bob, &mut bobs, &group, body, None, false)
            .await
            .unwrap();
    }
    client
        .send_group_edit_multi(&mut bob, &mut bobs, &group, &Change::edit("id", "edited"))
        .await
        .unwrap();
    let zoes = client.fetch_inbox(&mut zoe).await.unwrap();
    assert!(zoes.is_empty(), "{zoes:?}");
    let daves = client.fetch_inbox(&mut dave).await.unwrap();
    assert_eq!(group_texts(&daves), ["one", "two", "three", "four"]);
    let said = system_lines(&bobs);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("“carol” belongs to somebody else now"));
    // What is sealed without asking the relay passes her over as well.
    let typing = client.prepare_group_typing_fanout(&mut bob, &bobs, &group, true);
    let to_zoe = client.device_mailbox("carol", "0").unwrap();
    assert!(typing.unwrap().iter().all(|e| e.to.as_str() != to_zoe));

    // Off the lock, as the app sends: the same.
    let routes = client
        .fetch_member_routes(&bobs.members_listed("g"), "bob", Reuse::IfUnchanged)
        .await
        .unwrap();
    assert_eq!(routes.left_out().len(), 1);
    assert_eq!(routes.left_out()[0].why, WhyLeftOut::NewOwner);
    assert_eq!(routes.primary_key("dave"), Some(key(&dave).as_str()));
    assert_eq!(routes.primary_key("carol"), None);
}

/// bob changes his own username. The group goes on listing him under the old one, which leads to
/// him until somebody else has it: he is no recipient of his own messages under any name, or they
/// would wait for a session with himself. Nor is he told that he cannot be reached.
#[tokio::test]
async fn whoever_changed_their_username_still_writes_to_their_groups() {
    let client = relay(false).await;
    let mut bob = registered(&client, "bob").await;
    let mut carol = registered(&client, "carol").await;
    let members = [("bob", &bob), ("carol", &carol)];
    let (group, mut bobs) = group_of(&members, &bob);
    bob.rename("bobby").unwrap();
    client.register(&mut bob, 5).await.unwrap();
    client.release_username(&bob, "bob").await.unwrap();
    bobs.note_own_rename("bob", "bobby");

    let mut zoe = None;
    for body in ["one", "two"] {
        // As the app sends.
        let routes = client
            .fetch_member_routes(&bobs.members_listed("g"), "bobby", Reuse::Never)
            .await
            .unwrap();
        assert_eq!(routes.primary_key("carol"), Some(key(&carol).as_str()));
        assert_eq!(routes.primary_key("bob"), None, "to himself");
        assert!(routes.left_out().is_empty(), "{:?}", routes.left_out());
        // With the lock held, as an edit goes out.
        client
            .send_group_multi(&mut bob, &mut bobs, &group, body, None, false)
            .await
            .unwrap();
        client
            .send_group_edit_multi(&mut bob, &mut bobs, &group, &Change::edit("id", "edited"))
            .await
            .unwrap();
        assert_eq!(system_lines(&bobs), Vec::<String>::new());
        // And again with the old username somebody else's.
        if zoe.is_none() {
            zoe = Some(registered(&client, "bob").await);
        }
    }
    let got = client.fetch_inbox(&mut carol).await.unwrap();
    assert_eq!(group_texts(&got), ["one", "two"]);
    let zoes = client.fetch_inbox(zoe.as_mut().unwrap()).await.unwrap();
    assert!(zoes.is_empty(), "{zoes:?}");
}

/// The same after the account moved to a laptop: the group has the phone's key as well.
#[tokio::test]
async fn whoever_moved_and_changed_their_username_is_no_recipient_either() {
    let client = relay(false).await;
    let bob = registered(&client, "bob").await;
    let mut phone = registered(&client, "carol").await;
    let (_, phones) = group_of(&[("bob", &bob), ("carol", &phone)], &phone);
    let (mut laptop, _) = moved_to_a_laptop(&client, &mut phone).await;
    laptop.rename("caz").unwrap();
    client.register(&mut laptop, 5).await.unwrap();
    client.release_username(&laptop, "carol").await.unwrap();
    let routes = client
        .fetch_member_routes(&phones.members_listed("g"), "caz", Reuse::Never)
        .await
        .unwrap();
    assert_eq!(routes.primary_key("bob"), Some(key(&bob).as_str()));
    assert_eq!(routes.primary_key("carol"), None, "to herself");
    assert!(routes.left_out().is_empty(), "{:?}", routes.left_out());
}

/// A laptop linked to carol's account by its phone: the laptop, both histories and its device id.
async fn with_a_laptop(client: &Client, phone: &Account) -> (Account, History, History, String) {
    let mut phones = History::new();
    phones.know_this_device(&key(phone), &phone.ratchet_ref().signing_key());
    let mut laptop = account("carol");
    let request = client.create_link_request(&laptop);
    client
        .authorize_link(phone, &mut phones, &request, PASSWORD)
        .await
        .unwrap();
    let linked = client
        .complete_link(&mut laptop, &request, PASSWORD)
        .await
        .unwrap();
    (laptop, linked.history, phones, request.device_id)
}

/// Carol's primary role moves from her phone to a laptop, and the phone is unlinked.
async fn moved_to_a_laptop(client: &Client, phone: &mut Account) -> (Account, History) {
    let (mut laptop, mut laptops, mut phones, id) = with_a_laptop(client, phone).await;
    let old_id = client
        .offer_primary_transfer(phone, &mut phones, &id)
        .await
        .unwrap();
    let mailbox = client.device_mailbox("carol", &id).unwrap();
    let inbox = client.fetch_inbox_as(&mut laptop, &mailbox).await.unwrap();
    let (entry, demoted) = inbox
        .iter()
        .find_map(|e| match e {
            InboundEvent::PrimaryTransferOffered { entry, demoted, .. } => {
                Some((entry.clone(), demoted.clone()))
            }
            _ => None,
        })
        .expect("offered");
    client
        .accept_primary_transfer(&mut laptop, &mut laptops, &entry, &demoted)
        .await
        .unwrap();
    client
        .revoke_device(&laptop, &mut laptops, &old_id)
        .await
        .unwrap();
    (laptop, laptops)
}

/// carol moves her account's primary role to her laptop and unlinks the phone the group lists
/// her under: her name leads to another key, and it is still hers.
#[tokio::test]
async fn a_member_whose_primary_device_changed_still_gets_everything() {
    for older in [false, true] {
        let client = relay(older).await;
        let mut bob = registered(&client, "bob").await;
        let mut phone = registered(&client, "carol").await;
        let (group, mut bobs) = group_of(&[("bob", &bob), ("carol", &phone)], &bob);

        let (mut laptop, mut laptops) = moved_to_a_laptop(&client, &mut phone).await;

        for body in ["one", "two"] {
            client
                .send_group_multi(&mut bob, &mut bobs, &group, body, None, false)
                .await
                .unwrap();
        }
        let got = client.fetch_inbox(&mut laptop).await.unwrap();
        assert_eq!(group_texts(&got), ["one", "two"], "older relay: {older}");
        assert_eq!(system_lines(&bobs), Vec::<String>::new());
        let typing = client.prepare_group_typing_fanout(&mut bob, &bobs, &group, true);
        assert_eq!(typing.unwrap().len(), 1);

        // And what she writes from the laptop is hers: the member the group lists. (An older
        // relay cannot tell bob that it was she who moved.)
        client
            .send_group_multi(&mut laptop, &mut laptops, &group, "hers", None, false)
            .await
            .unwrap();
        for event in client.fetch_inbox(&mut bob).await.unwrap() {
            bobs.apply(&event);
        }
        assert!(texts(&bobs).is_empty(), "nobody was asked yet");
        look(&client, &mut bobs).await;
        let hers = vec![(key(&phone), "hers".to_string())];
        assert_eq!(texts(&bobs), if older { vec![] } else { hers });
    }
}

/// What the app does when a group event waits (`History::next_look`).
async fn look(client: &Client, h: &mut History) {
    let look = h.next_look().expect("something waits for a look");
    let names: Vec<&str> = look.names.iter().map(String::as_str).collect();
    let found = client.look_up(&names, Reuse::IfUnchanged).await.unwrap();
    for change in h.changed_keys(&look, &found) {
        if client.handed_on(&change, true).await.unwrap() {
            h.note_handed_on(&change.from, &change.to);
        }
    }
    h.conclude_look(&look, Some(&found), now());
}

/// Who wrote what in the group, as this history shows it.
fn texts(h: &History) -> Vec<(String, String)> {
    let messages = &h.group("g").unwrap().messages;
    let texts = messages.iter().filter(|m| !m.system);
    texts
        .map(|m| (m.sender.clone().unwrap_or_default(), m.body.clone()))
        .collect()
}

/// carol made the group on her linked laptop, so it lists her under that device's key: what is
/// sent to the group reaches her, on every device, and what her phone writes there is hers.
#[tokio::test]
async fn a_member_listed_by_a_linked_devices_key_gets_everything() {
    for older in [false, true] {
        let client = relay(older).await;
        let mut bob = registered(&client, "bob").await;
        let mut phone = registered(&client, "carol").await;
        let (mut laptop, _, mut phones, id) = with_a_laptop(&client, &phone).await;
        let (group, mut bobs) = group_of(&[("carol", &laptop), ("bob", &bob)], &bob);
        client
            .send_group_multi(&mut bob, &mut bobs, &group, "one", None, false)
            .await
            .unwrap();
        assert_eq!(system_lines(&bobs), Vec::<String>::new(), "older: {older}");
        let mailbox = client.device_mailbox("carol", &id).unwrap();
        let got = client.fetch_inbox_as(&mut laptop, &mailbox).await.unwrap();
        assert_eq!(group_texts(&got), ["one"]);
        let got = client.fetch_inbox(&mut phone).await.unwrap();
        assert_eq!(group_texts(&got), ["one"]);

        client
            .send_group_multi(&mut phone, &mut phones, &group, "hers", None, false)
            .await
            .unwrap();
        for event in client.fetch_inbox(&mut bob).await.unwrap() {
            bobs.apply(&event);
        }
        look(&client, &mut bobs).await;
        let hers = vec![(key(&laptop), "hers".to_string())];
        assert_eq!(texts(&bobs), if older { vec![] } else { hers });
    }
}

/// The group lists carol's username with a key that was never hers: whoever has the username is
/// not known to be who the group means. Everybody else gets the message.
#[tokio::test]
async fn a_username_that_never_had_the_listed_key_is_left_out() {
    let client = relay(false).await;
    let mut bob = registered(&client, "bob").await;
    let mut carol = registered(&client, "carol").await;
    let mut dave = registered(&client, "dave").await;
    let other = account("somebody");
    let members = [("bob", &bob), ("carol", &other), ("dave", &dave)];
    let (group, mut bobs) = group_of(&members, &bob);
    for body in ["one", "two"] {
        client
            .send_group_multi(&mut bob, &mut bobs, &group, body, None, false)
            .await
            .unwrap();
    }
    let daves = client.fetch_inbox(&mut dave).await.unwrap();
    assert_eq!(group_texts(&daves), ["one", "two"]);
    let carols = client.fetch_inbox(&mut carol).await.unwrap();
    assert!(group_texts(&carols).is_empty());
    let said = system_lines(&bobs);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("does not lead to the person this group lists"));
}

/// The way from the key a group lists to the one the name has now begins with the signing key that
/// is known here for the listed one, or it leads to nobody the group means.
#[tokio::test]
async fn a_way_that_begins_with_another_signing_key_is_not_followed() {
    let (client, state) = relay_with_state(false, 2).await;
    let bob = registered(&client, "bob").await;
    let (carol, other) = (account("carol"), account("somebody"));
    let signs = |a: &Account| a.ratchet_ref().signing_key();
    let hash = client_core::identity_hash_for("carol");
    let hers = KtEntry::new_claim(hash.clone(), key(&carol), signs(&carol), now(), |p| {
        carol.ratchet_ref().sign(p)
    });
    state.inner.lock().unwrap().kt.append(hers).unwrap();
    let (_, mut bobs) = group_of(&[("bob", &bob), ("carol", &carol)], &bob);
    let newcomer = bobs.clone();
    bobs.pin_contact("carol", &key(&carol), true);
    client
        .resolve_account_devices(&mut bobs, "carol")
        .await
        .unwrap();

    let entry = |seq, holder: &Account, prev: &Account, released| {
        let (key, signer) = (key(holder), signs(prev));
        KtEntry::new_rotation(
            seq,
            hash.clone(),
            key,
            signer.clone(),
            signer,
            now(),
            released,
            |p| prev.ratchet_ref().sign(p),
        )
    };
    let claim = KtEntry::new_reclaim(2, hash.clone(), key(&carol), signs(&other), now(), |p| {
        other.ratchet_ref().sign(p)
    });
    for entry in [
        entry(1, &carol, &carol, true),
        claim,
        entry(3, &other, &other, false),
    ] {
        state.inner.lock().unwrap().kt.append(entry).unwrap();
    }
    for (h, left_out) in [(&bobs, true), (&newcomer, false)] {
        let routes = client
            .fetch_member_routes(&h.members_listed("g"), "bob", Reuse::Never)
            .await
            .unwrap();
        let why: Vec<_> = routes.left_out().iter().map(|l| l.why).collect();
        let refused = vec![WhyLeftOut::Refused];
        assert_eq!(why, if left_out { refused } else { vec![] });
    }
    client
        .resolve_account_devices(&mut bobs, "carol")
        .await
        .unwrap();
    let change = bobs.parted_contact("carol").expect("another key now");
    assert!(!client.handed_on(&change, true).await.unwrap());
}

/// carol moved to her laptop, unlinked the phone, and changed her username, and the group has the
/// new username with the phone's key. Nothing in the log leads from that key to that username:
/// she is reached by whoever knows already that the laptop has her account now.
#[tokio::test]
async fn a_member_who_moved_and_was_renamed_is_reached_by_who_knows() {
    for known in [false, true] {
        let client = relay(false).await;
        let mut bob = registered(&client, "bob").await;
        let mut phone = registered(&client, "carol").await;
        let (group, mut bobs) = group_of(&[("bob", &bob), ("caz", &phone)], &bob);
        bobs.pin_contact("carol", &key(&phone), true);
        let (mut laptop, _) = moved_to_a_laptop(&client, &mut phone).await;
        client
            .resolve_account_devices(&mut bobs, "carol")
            .await
            .unwrap();
        let change = bobs.parted_contact("carol").expect("another key now");
        assert!(client.handed_on(&change, true).await.unwrap());
        if known {
            bobs.note_handed_on(&change.from, &change.to);
        }
        laptop.rename("caz").unwrap();
        client.register(&mut laptop, 5).await.unwrap();
        client.release_username(&laptop, "carol").await.unwrap();

        client
            .send_group_multi(&mut bob, &mut bobs, &group, "one", None, false)
            .await
            .unwrap();
        let got = client.fetch_inbox(&mut laptop).await.unwrap();
        let expected: &[&str] = if known { &["one"] } else { &[] };
        assert_eq!(group_texts(&got), expected);
        assert_eq!(system_lines(&bobs).len(), usize::from(!known));
    }
}

/// A member the relay does not know keeps nobody else from getting a message, an edit or the
/// epoch that removes them.
#[tokio::test]
async fn a_member_who_cannot_be_found_does_not_fail_the_group() {
    let client = relay(false).await;
    let mut bob = registered(&client, "bob").await;
    let mut dave = registered(&client, "dave").await;
    let ghost = account("ghost");
    let (group, mut bobs) = group_of(&[("bob", &bob), ("ghost", &ghost), ("dave", &dave)], &bob);
    for body in ["one", "two"] {
        client
            .send_group_multi(&mut bob, &mut bobs, &group, body, None, false)
            .await
            .unwrap();
    }
    let daves = client.fetch_inbox(&mut dave).await.unwrap();
    assert_eq!(group_texts(&daves), ["one", "two"]);
    let said = system_lines(&bobs);
    assert_eq!(
        said,
        ["There is no “ghost” on this relay, so this group's messages do not reach them."]
    );

    let admin = bobs.group("g").unwrap().admin.clone().unwrap();
    let mut left = group.members.clone();
    left.retain(|m| m.username != "ghost");
    let epoch = client
        .group_membership_epoch(&bob, &admin, "g", &left)
        .unwrap();
    client
        .send_group_roster(&mut bob, &group.members, &epoch, "walks", None, None)
        .await
        .unwrap();
    client
        .send_group_roster_multi(&mut bob, &mut bobs, &group, &epoch, "walks", None, None)
        .await
        .unwrap();
    let daves = client.fetch_inbox(&mut dave).await.unwrap();
    let epochs = daves
        .iter()
        .filter(|e| matches!(e, InboundEvent::GroupRosterUpdate { .. }));
    assert_eq!(epochs.count(), 2);
}

/// Our own name unknown to the relay is not a group whose members are gone.
#[tokio::test]
async fn a_relay_that_knows_nobody_leaves_nobody_out() {
    let client = relay(false).await;
    let (bob, dave) = (account("bob"), account("dave"));
    let (_, bobs) = group_of(&[("bob", &bob), ("dave", &dave)], &bob);
    let routes = client
        .fetch_member_routes(&bobs.members_listed("g"), "bob", Reuse::Never)
        .await;
    assert!(routes.is_err(), "{routes:?}");
}
