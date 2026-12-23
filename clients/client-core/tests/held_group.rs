//! A group message from a member's linked device that the recipient has not heard of yet.
//! Through the real relay and its key-transparency log.

use client_core::{Client, Group, GroupMemberEntry, GroupMembershipEpoch, History, Reuse};
use crypto_core::{create_account_with_username, Account};

mod common;
use common::spawn_relay;

const PASSWORD: &str = "Carol-Password-123!";

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn key(account: &Account) -> String {
    account.ratchet_ref().identity_key()
}

/// Another device linked to carol's account, and its history.
async fn link(client: &Client, carol: &Account, history: &mut History) -> (Account, History) {
    let (mut device, _) = create_account_with_username("carol", "Device-Password-99!").unwrap();
    let req = client.create_link_request(&device);
    client
        .authorize_link(carol, history, &req, PASSWORD)
        .await
        .unwrap();
    let linked = client
        .complete_link(&mut device, &req, PASSWORD)
        .await
        .unwrap();
    (device, linked.history)
}

/// What the app does when a group event waits: every member of the group looked up, then what
/// waits judged by all the answers. Returns how much of it was shown.
async fn look(client: &Client, history: &mut History) -> usize {
    let look = history.next_look().expect("something waits for a look");
    let names: Vec<&str> = look.names.iter().map(String::as_str).collect();
    let found = client.look_up(&names, Reuse::IfUnchanged).await.unwrap();
    history.conclude_look(&look, Some(&found), now()).len()
}

/// carol links a laptop after eli last looked at her devices, and writes to their group from
/// it. eli holds what he cannot attribute (it must not be shown on its own word), looks at the
/// group's members, and shows it as hers. Her later messages from the laptop are shown at once.
#[tokio::test]
async fn a_new_devices_group_message_is_shown_once_the_members_were_looked_at() {
    let (base, ws, _state) = spawn_relay().await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, &ws, &pinned);
    let (mut maya, _) = create_account_with_username("maya", "Maya-Password-123!").unwrap();
    let (mut carol, _) = create_account_with_username("carol", PASSWORD).unwrap();
    let (mut eli, _) = create_account_with_username("eli", "Eli-Password-123!").unwrap();
    for account in [&mut maya, &mut carol, &mut eli] {
        client.register(account, 5).await.unwrap();
    }
    let members = [("maya", &maya), ("carol", &carol), ("eli", &eli)]
        .map(|(username, account)| GroupMemberEntry {
            username: username.into(),
            identity_key: key(account),
        })
        .to_vec();
    let epoch = GroupMembershipEpoch::genesis(
        "trio".into(),
        members,
        maya.ratchet_ref().signing_key(),
        key(&maya),
        now(),
        |p| maya.ratchet_ref().sign(p),
    );
    let mut elis = History::new();
    elis.set_self_primary_key(&key(&eli));
    elis.adopt_group_epoch(&epoch);
    let group = Group {
        id: "trio".into(),
        name: "trio".into(),
        members: elis.group("trio").unwrap().members.clone(),
    };

    let mut carols = History::new();
    let _tablet = link(&client, &carol, &mut carols).await;
    client
        .resolve_account_devices(&mut elis, "carol")
        .await
        .unwrap();
    let (mut laptop, mut laptops) = link(&client, &carol, &mut carols).await;

    let shown = |h: &History| -> Vec<(Option<String>, String)> {
        let messages = &h.group("trio").unwrap().messages;
        messages
            .iter()
            .map(|m| (m.sender.clone(), m.body.clone()))
            .collect()
    };
    let from_carol = |bodies: &[&str]| -> Vec<(Option<String>, String)> {
        bodies
            .iter()
            .map(|body| (Some(key(&carol)), body.to_string()))
            .collect()
    };
    for text in ["one", "two"] {
        client
            .send_group_multi(&mut laptop, &mut laptops, &group, text, None, false)
            .await
            .unwrap();
    }
    for event in client.fetch_inbox(&mut eli).await.unwrap() {
        elis.apply(&event);
    }
    assert_eq!(shown(&elis), [], "shown before anybody vouched for it");

    assert_eq!(look(&client, &mut elis).await, 2);
    assert_eq!(shown(&elis), from_carol(&["one", "two"]));
    assert!(elis.next_look().is_none());
    client
        .send_group_multi(&mut laptop, &mut laptops, &group, "three", None, false)
        .await
        .unwrap();
    for event in client.fetch_inbox(&mut eli).await.unwrap() {
        elis.apply(&event);
    }
    assert_eq!(shown(&elis), from_carol(&["one", "two", "three"]));
}
