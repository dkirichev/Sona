//! What is done to a group, told to everybody in it against the real relay: every device of every
//! member and our own others, whatever became of one member's account.

use client_core::history::{GroupNews, Unsent, WhyLeftOut};
use client_core::multidevice::{ToldGroup, KEYLESS_NOTED_SECS};
use client_core::{Client, History, Reuse};
use crypto_core::{create_account_with_username, Account};

mod common;

const PASSWORD: &str = "Some-Password-123!";
const ROOM: usize = 384;

struct Device {
    client: Client,
    account: Account,
    history: History,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn client_for(base: (&str, &str)) -> Client {
    let pinned = Client::fetch_kt_pubkey(base.0, None).await.unwrap();
    Client::new(base.0, base.1, &pinned)
}

impl Device {
    async fn new(name: &str, base: (&str, &str)) -> Self {
        let client = client_for(base).await;
        let (mut account, _) = create_account_with_username(name, PASSWORD).unwrap();
        client.register(&mut account, 20).await.unwrap();
        let mut history = History::new();
        let ratchet = account.ratchet_ref();
        history.know_this_device(&ratchet.identity_key(), &ratchet.signing_key());
        history.set_request_prefs(false, true);
        Device {
            client,
            account,
            history,
        }
    }

    async fn link(&mut self, base: (&str, &str)) -> Device {
        let client = client_for(base).await;
        let name = self.account.account_id().to_string();
        let (mut account, _) = create_account_with_username(&name, "Other-Password-9!").unwrap();
        let request = client.create_link_request(&account);
        self.client
            .authorize_link(&self.account, &mut self.history, &request, PASSWORD)
            .await
            .unwrap();
        let linked = client.complete_link(&mut account, &request, PASSWORD);
        let mut history = linked.await.unwrap().history;
        // (Whether strangers' invites wait is set on each device.)
        history.set_request_prefs(false, true);
        Device {
            client,
            account,
            history,
        }
    }

    fn key(&self) -> String {
        self.account.ratchet_ref().identity_key()
    }

    /// Ask the relay for the devices of everybody `group` is to be told of something, and open a
    /// session with each that has keys.
    async fn routes(&mut self, group: &str) -> client_core::multidevice::FanRoutes {
        let to = self.history.group_changes_for(group, true);
        let to = to.unwrap_or_else(|| self.history.members_listed(group));
        let me = self.account.account_id().to_string();
        let routes = self.client.fetch_member_routes(&to, &me, Reuse::Never);
        let mut routes = routes.await.unwrap();
        assert!(routes.pin_members(&mut self.history).unwrap().is_empty());
        routes.note_left_out(&mut self.history, group, now());
        let device = self.history.self_device_id();
        let missing = routes.missing(&self.client, &self.account, &device);
        let (fetched, none) = self.client.fetch_device_keys(&missing).await;
        routes.set_without_keys(none);
        self.client
            .install_device_sessions(&mut self.account, &fetched);
        routes
    }

    /// Tell `group` what is put down for it, and post that.
    async fn tell(&mut self, group: &str) -> ToldGroup {
        let routes = self.routes(group).await;
        let (account, history) = (&mut self.account, &mut self.history);
        let told = self
            .client
            .tell_group(&routes, account, history, group, ROOM);
        self.post().await;
        told.unwrap()
    }

    async fn post(&mut self) {
        for envelope in self.history.outbox_due_in_order(u64::MAX) {
            self.client.post_envelope(&envelope).await.unwrap();
            self.history.outbox_accepted(&envelope);
        }
    }

    async fn reads(&mut self) {
        let mailbox = self
            .client
            .device_mailbox(self.account.account_id(), &self.history.self_device_id())
            .unwrap();
        let inbox = self.client.fetch_inbox_as(&mut self.account, &mailbox);
        let inbox = inbox.await.unwrap();
        println!("{} on {mailbox}: {inbox:?}", self.account.account_id());
        for event in inbox {
            self.history.apply(&event);
        }
    }

    fn says(&mut self, group: &str, text: &str) -> Unsent {
        let m: Unsent = serde_json::from_value(serde_json::json!({
            "msg_id": client_core::callstate::random_call_id(),
            "convo": group, "group": true, "body": text, "typed_at": now(),
        }))
        .unwrap();
        self.history.queue_unsent(m.clone());
        m
    }
}

fn members(h: &History, group: &str) -> Vec<String> {
    let g = h.group(group).unwrap();
    let mut names: Vec<String> = g.members.iter().map(|m| m.username.clone()).collect();
    names.sort();
    names
}

/// A group of three people with two devices each but the last: it is made, a member is added and
/// removed, and what else there is, and every device knows — also one linked after a change was
/// made here and before it was told.
#[tokio::test]
async fn a_change_reaches_every_device_of_everybody() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let mut phone = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let mut carol = Device::new("carol", base).await;
    let bobs = phone.client.add_contact(&mut phone.account, "bob");
    let bobs = bobs.await.unwrap();
    let carols = phone.client.add_contact(&mut phone.account, "carol");
    let carols = carols.await.unwrap();
    let mut laptop = phone.link(base).await;

    let (group, epoch) = phone.client.new_group(&phone.account, "wlaks", &[bobs]);
    let g = group.id.as_str();
    phone.history.start_group(&epoch, "wlaks", now()).unwrap();
    // Bob links a laptop before he hears of it.
    let mut bobs_laptop = bob.link(base).await;
    phone.tell(g).await;
    for d in [&mut laptop, &mut bob, &mut bobs_laptop] {
        d.reads().await;
        assert_eq!(d.history.group(g).unwrap().name, "wlaks");
        assert_eq!(members(&d.history, g), ["alice", "bob"]);
    }

    let m = phone.says(g, "hi");
    let routes = phone.routes(g).await;
    let (account, history) = (&mut phone.account, &mut phone.history);
    let sealed = phone.client.seal_unsent(&routes, account, history, &m, "");
    let sender = phone.account.ratchet_ref().identity_key();
    phone
        .history
        .seal_unsent(&m.msg_id, &sender, sealed.unwrap().copies, 0);
    let mut list = phone.history.group(g).unwrap().members.clone();
    list.push(client_core::GroupMember {
        username: "carol".into(),
        identity_key: carols.identity_key.clone(),
    });
    let admin = phone.history.group_admin(g).unwrap();
    let epoch = phone
        .client
        .group_membership_epoch(&phone.account, admin, g, &list)
        .unwrap();
    phone.history.hand_on_epoch(&epoch, now()).unwrap();
    assert!(phone.history.react_group(g, &m.msg_id, "", "👍", true));
    let reaction = GroupNews::Reaction {
        msg_id: &m.msg_id,
        emoji: "👍",
        add: true,
    };
    phone.history.tell_group(g, reaction, now());
    phone.history.rename_group(g, "walks");
    phone
        .history
        .tell_group(g, GroupNews::Renamed { name: "walks" }, now());
    let picture = "data:image/png;base64,iVBORw0KGgo=".to_string();
    phone.history.set_group_avatar(g, Some(picture.clone()));
    phone.history.tell_group(g, GroupNews::Picture, now());
    phone.tell(g).await;
    assert!(phone.history.groups_to_tell().is_empty());
    for d in [&mut laptop, &mut bob, &mut bobs_laptop] {
        d.reads().await;
        let there = d.history.group(g).unwrap();
        assert_eq!(
            (there.name.as_str(), &there.avatar),
            ("walks", &Some(picture.clone()))
        );
        assert_eq!(members(&d.history, g), ["alice", "bob", "carol"]);
        let m = d.history.group_message(g, &m.msg_id).unwrap();
        assert_eq!((m.body.as_str(), m.reactions.len()), ("hi", 1));
    }
    carol.reads().await;
    assert_eq!(members(&carol.history, g), ["alice", "bob", "carol"]);

    // Bob is removed: his two devices hear of that.
    let mut list = phone.history.group(g).unwrap().members.clone();
    list.retain(|m| m.username != "bob");
    let admin = phone.history.group_admin(g).unwrap();
    let epoch = phone
        .client
        .group_membership_epoch(&phone.account, admin, g, &list)
        .unwrap();
    phone.history.hand_on_epoch(&epoch, now()).unwrap();
    phone.tell(g).await;
    for (d, left) in [
        (&mut laptop, false),
        (&mut carol, false),
        (&mut bob, true),
        (&mut bobs_laptop, true),
    ] {
        d.reads().await;
        assert_eq!(d.history.group(g).unwrap().left, left);
    }
}

/// carol deleted her account. A device that never wrote to her cannot open a session with her any
/// more: everybody else gets what is said to the group and done to it, at once. The thread says
/// that it does not reach her when the relay has been saying so for a while, once.
#[tokio::test]
async fn a_deleted_account_in_a_group_keeps_nothing_from_the_others() {
    let (base, ws, _state) = common::spawn_relay().await;
    let base = (base.as_str(), ws.as_str());
    let mut alice = Device::new("alice", base).await;
    let mut bob = Device::new("bob", base).await;
    let carol = Device::new("carol", base).await;
    let contact = |d: &Device, name: &str| client_core::contact_for(name, &d.key());
    let both = [contact(&bob, "bob"), contact(&carol, "carol")];
    let (group, epoch) = alice.client.new_group(&alice.account, "walks", &both);
    let g = group.id.as_str();
    bob.history.adopt_group_epoch(&epoch);
    let released = carol.client.release_username(&carol.account, "carol");
    released.await.unwrap();
    let deleted = carol.client.delete_account(&carol.account, &[]);
    deleted.await.unwrap();

    alice.history.adopt_group_epoch(&epoch);
    let m = alice.says(g, "hi");
    alice.history.rename_group(g, "runs");
    alice
        .history
        .tell_group(g, GroupNews::Renamed { name: "runs" }, now());
    let routes = alice.routes(g).await;
    assert_eq!(routes.unreachable(&alice.account), ["carol"]);
    assert!(routes.reaches_somebody(&alice.account) && routes.left_out().is_empty());
    let sender = alice.key();
    let (account, history) = (&mut alice.account, &mut alice.history);
    let sealed = alice.client.seal_unsent(&routes, account, history, &m, "");
    let copies = sealed.unwrap().copies;
    assert_eq!((copies.theirs.len(), copies.owed.len()), (1, 1));
    alice.history.seal_unsent(&m.msg_id, &sender, copies, 0);
    alice.tell(g).await;
    bob.reads().await;
    assert_eq!(bob.history.group(g).unwrap().name, "runs");
    assert!(bob.history.group_message(g, &m.msg_id).is_some());
    // For her alone it stays put down.
    assert!(alice.history.groups_to_tell().is_empty());
    let waits: Vec<String> = alice
        .history
        .group_changes_need(g)
        .map(Into::into)
        .collect();
    assert_eq!(waits, [carol.key()]);

    let lines = |h: &History| -> Vec<String> {
        let messages = h.group(g).unwrap().messages.iter();
        messages
            .filter(|m| m.system)
            .map(|m| m.body.clone())
            .collect()
    };
    let routes = alice.routes(g).await;
    for (after, news) in [(10, false), (KEYLESS_NOTED_SECS + 5, true), (1000, false)] {
        let (account, history) = (&alice.account, &mut alice.history);
        let said = routes.note_without_keys(account, history, g, now() + after);
        assert_eq!(said, news, "after {after} s");
        // (Whom the relay lists is reached, as far as that goes.)
        routes.note_left_out(history, g, now() + after);
    }
    let said = lines(&alice.history);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("no keys for “carol”"), "{said:?}");
    let record = alice.history.group(g).unwrap();
    assert_eq!(record.left_out[0].why, WhyLeftOut::NoKeys);
}
