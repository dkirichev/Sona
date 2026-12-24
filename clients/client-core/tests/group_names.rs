//! A group whose members change their usernames, or move to another device, against the real relay:
//! who gets what is sent to it, and the lists its admin's device signs for it
//! (`history::known_names`, `history::renewal`).

use client_core::history::AdminKey;
use client_core::multidevice::Confirmed;
use client_core::{
    contact_for, Client, Group, GroupMember, GroupMemberEntry, GroupMembershipEpoch, History,
    InboundEvent, Reuse,
};
use crypto_core::{create_account_with_username, Account};
use server::{app, AppState};

const PASSWORD: &str = "A-Password-of-123!";

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn relay() -> Client {
    let state = AppState::new(server::Config {
        release_grace_secs: 0,
        ..server::Config::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app(state).into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned)
}

/// One device: its account, its history, the mailbox it reads.
struct Device {
    account: Account,
    history: History,
    id: String,
}

impl Device {
    fn key(&self) -> String {
        self.account.ratchet_ref().identity_key()
    }

    fn signs(&self) -> String {
        self.account.ratchet_ref().signing_key()
    }

    fn name(&self) -> String {
        self.account.account_id().to_string()
    }

    /// What arrived, applied, with the names it brought looked up as the app does.
    async fn reads(&mut self, client: &Client) -> Vec<String> {
        let mailbox = client.device_mailbox(&self.name(), &self.id).unwrap();
        let inbox = client.fetch_inbox_as(&mut self.account, &mailbox).await;
        let mut texts = Vec::new();
        for event in inbox.unwrap() {
            if let InboundEvent::GroupMessage { body, .. } = &event {
                texts.push(body.clone());
            }
            self.history.apply(&event);
        }
        for name in self.history.names_to_remember() {
            match client.look_up_name(&name).await {
                Ok(Some(found)) => {
                    self.history.remember_name(&name, &found);
                }
                Ok(None) => self.history.note_name_given_up(&name, None),
                Err(e) => panic!("{name}: {e}"),
            }
        }
        for change in self.history.replaced_members(&self.name()) {
            if client.handed_on(&change, true).await.unwrap() {
                self.history.note_handed_on(&change.from, &change.to);
            }
        }
        texts
    }

    fn members(&self) -> Vec<(String, String)> {
        let members = self.history.group("g").unwrap().members.iter();
        members
            .map(|m| (m.username.clone(), m.identity_key.clone()))
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.members().into_iter().map(|(name, _)| name).collect()
    }

    fn group(&self) -> Group {
        Group {
            id: "g".into(),
            name: "walks".into(),
            members: self.history.group("g").unwrap().members.clone(),
        }
    }

    async fn writes(&mut self, client: &Client, body: &str) {
        let group = self.group();
        client
            .send_group_multi(
                &mut self.account,
                &mut self.history,
                &group,
                body,
                None,
                false,
            )
            .await
            .unwrap();
    }

    /// What was put down for the group goes out, as by the app's task for it (`cmd::group_news`):
    /// all of it is sealed, and the first `most` copies are posted.
    async fn tells(&mut self, client: &Client, most: usize) {
        let to = self.history.group_changes_for("g", true).unwrap();
        let me = self.name();
        let routes = client.fetch_member_routes(&to, &me, Reuse::Never);
        let mut routes = routes.await.unwrap();
        assert!(routes.pin_members(&mut self.history).unwrap().is_empty());
        let device = self.history.self_device_id();
        let missing = routes.missing(client, &self.account, &device);
        let (fetched, none) = client.fetch_device_keys(&missing).await;
        routes.set_without_keys(none);
        client.install_device_sessions(&mut self.account, &fetched);
        let (account, history) = (&mut self.account, &mut self.history);
        let told = client.tell_group(&routes, account, history, "g", 384);
        assert!(told.unwrap().changed);
        self.posts(client, most).await;
    }

    async fn posts(&mut self, client: &Client, most: usize) {
        let due = self.history.outbox_due_in_order(u64::MAX);
        for envelope in due.into_iter().take(most) {
            client.post_envelope(&envelope).await.unwrap();
            self.history.outbox_accepted(&envelope);
        }
    }

    /// The app ends, and starts with what it wrote.
    fn starts_again(&mut self) {
        let written = serde_json::to_string(&self.history).unwrap();
        self.history = serde_json::from_str(&written).unwrap();
    }

    async fn signs_what_is_due(&mut self, client: &Client) -> usize {
        let signed = self.puts_down_what_is_due(client).await;
        if signed > 0 {
            self.tells(client, usize::MAX).await;
        }
        signed
    }

    /// What the app does with a list that is due (`group_list`). How many it signed.
    async fn puts_down_what_is_due(&mut self, client: &Client) -> usize {
        let mut signed = 0;
        loop {
            let (key, signs, name) = (self.key(), self.signs(), self.name());
            let Some(list) = self.history.new_list("g", &key, &signs, &name) else {
                return signed;
            };
            let new_admin = match client.confirm_list(&list, &key).await.unwrap() {
                Confirmed::Yes { new_admin } => new_admin,
                Confirmed::No(names) => {
                    for (name, now) in &names {
                        self.history.note_name_given_up(name, now.as_deref());
                    }
                    continue;
                }
                Confirmed::Moved(moved) => {
                    for (change, found) in &moved {
                        self.history.note_handed_on(&change.from, &change.to);
                        self.history.remember_name(&change.username, found);
                    }
                    continue;
                }
                Confirmed::NeverPrimary => {
                    self.history.note_never_primary();
                    continue;
                }
                Confirmed::NotOurs => return signed,
            };
            let admin = self.history.group_admin("g").unwrap().clone();
            let epoch = client
                .sign_list(&self.account, &admin, &list, new_admin.as_deref())
                .unwrap();
            self.history.hand_on_epoch(&epoch, now()).unwrap();
            signed += 1;
        }
    }

    /// The username changes, and everybody who is to be told is.
    async fn renames(&mut self, client: &Client, name: &str) {
        let before = self.name();
        self.account.rename(name).unwrap();
        client.register(&mut self.account, 5).await.unwrap();
        client
            .release_username(&self.account, &before)
            .await
            .unwrap();
        self.history.note_own_rename(&before, name);
        self.history.note_own_name(name);
        for (username, key) in self.history.members_to_tell() {
            let to = contact_for(&username, &key);
            let copies = client.seal_rename(&mut self.account, &self.history, &to, name);
            for posted in client.post_envelopes_concurrent(&copies.unwrap()).await {
                posted.unwrap();
            }
        }
    }

    /// A device linked to this account.
    async fn links(&mut self, client: &Client) -> Device {
        let mut account = create_account_with_username(&self.name(), PASSWORD)
            .unwrap()
            .0;
        let request = client.create_link_request(&account);
        client
            .authorize_link(&self.account, &mut self.history, &request, PASSWORD)
            .await
            .unwrap();
        let linked = client
            .complete_link(&mut account, &request, PASSWORD)
            .await
            .unwrap();
        Device {
            account,
            history: linked.history,
            id: request.device_id,
        }
    }

    /// The primary role moves to `to`, as far as `to` has a part in it.
    async fn hands_the_primary_role_to(&mut self, client: &Client, to: &mut Device) {
        client
            .offer_primary_transfer(&mut self.account, &mut self.history, &to.id)
            .await
            .unwrap();
        let mailbox = client.device_mailbox(&to.name(), &to.id).unwrap();
        let inbox = client.fetch_inbox_as(&mut to.account, &mailbox).await;
        let offer = inbox.unwrap().into_iter().find_map(|e| match e {
            InboundEvent::PrimaryTransferOffered { entry, demoted, .. } => Some((entry, demoted)),
            _ => None,
        });
        let (entry, demoted) = offer.expect("offered");
        client
            .accept_primary_transfer(&mut to.account, &mut to.history, &entry, &demoted)
            .await
            .unwrap();
        to.id = "0".into();
    }
}

/// `names`, each with one device, in a group that the first is the admin of; all of them have a
/// session with each other.
async fn group_of(client: &Client, names: &[&str]) -> Vec<Device> {
    let mut devices = devices(client, names).await;
    list_them(&mut devices);
    for d in &mut devices {
        d.writes(client, "hello").await;
    }
    for d in &mut devices {
        d.reads(client).await;
    }
    devices
}

/// `names`, each registered with one device.
async fn devices(client: &Client, names: &[&str]) -> Vec<Device> {
    let mut devices = Vec::new();
    for name in names {
        let mut account = create_account_with_username(name, PASSWORD).unwrap().0;
        client.register(&mut account, 40).await.unwrap();
        let mut history = History::new();
        let ratchet = account.ratchet_ref();
        history.know_this_device(&ratchet.identity_key(), &ratchet.signing_key());
        let id = "0".to_string();
        devices.push(Device {
            account,
            history,
            id,
        });
    }
    devices
}

/// The group's first list: `devices`, signed by the first of them.
fn list_them(devices: &mut [Device]) {
    let entries = devices.iter().map(|d| GroupMemberEntry {
        username: d.name(),
        identity_key: d.key(),
    });
    let admin = &devices[0];
    let epoch = GroupMembershipEpoch::genesis(
        "g".into(),
        entries.collect(),
        admin.signs(),
        admin.key(),
        now(),
        |p| admin.account.ratchet_ref().sign(p),
    );
    for d in devices {
        d.history.adopt_group_epoch(&epoch);
    }
}

fn member(name: &str, d: &Device) -> (String, String) {
    (name.to_string(), d.key())
}

/// dana, whom nobody has as a contact, changes her username and links a laptop then. Everybody
/// she told shows her by it, and the laptop gets what they write, before any new list. The
/// admin's device signs one list, once; eli, who was told nothing, has her new name by that and
/// reaches the laptop too.
#[tokio::test]
async fn a_member_who_changed_their_username_stays_whole_in_the_group() {
    let client = relay().await;
    let mut devices = group_of(&client, &["ann", "bob", "dana", "eli"]).await;
    let mut eli = devices.pop().unwrap();
    let mut dana = devices.pop().unwrap();
    let mut bob = devices.pop().unwrap();
    let mut ann = devices.pop().unwrap();

    dana.renames(&client, "danae").await;
    assert_eq!(dana.names(), ["ann", "bob", "danae", "eli"]);
    // (What came for eli is lost on its way.)
    let mailbox = client.device_mailbox("eli", "0").unwrap();
    let lost = client.fetch_inbox_as(&mut eli.account, &mailbox).await;
    assert_eq!(lost.unwrap().len(), 1);
    bob.reads(&client).await;
    assert_eq!(bob.names(), ["ann", "bob", "danae", "eli"]);
    assert_eq!(bob.signs_what_is_due(&client).await, 0, "not the admin");

    let mut laptop = dana.links(&client).await;
    bob.writes(&client, "one").await;
    assert_eq!(laptop.reads(&client).await, ["one"]);
    assert_eq!(dana.reads(&client).await, ["one"]);
    eli.reads(&client).await;
    eli.writes(&client, "two").await;
    assert_eq!(eli.names(), ["ann", "bob", "dana", "eli"]);
    assert_eq!(laptop.reads(&client).await, Vec::<String>::new());

    ann.reads(&client).await;
    assert_eq!(ann.names(), ["ann", "bob", "danae", "eli"]);
    assert_eq!(ann.signs_what_is_due(&client).await, 1);
    assert_eq!(ann.signs_what_is_due(&client).await, 0);
    for d in [&mut bob, &mut dana, &mut eli, &mut laptop] {
        d.reads(&client).await;
        let g = d.history.group("g").unwrap();
        assert_eq!(g.admin.as_ref().unwrap().epoch_seq, 1);
        assert_eq!(d.members()[2].0, "danae");
        assert!(
            !g.left && g.messages.iter().all(|m| !m.system),
            "{:?}",
            g.messages
        );
    }
    eli.writes(&client, "three").await;
    assert_eq!(laptop.reads(&client).await, ["three"]);
    laptop.writes(&client, "from the laptop").await;
    assert_eq!(eli.reads(&client).await, ["from the laptop"]);
}

/// Before the list is signed the relay is asked again: she has yet another username by now, and
/// had given that one up. Nor is it hers if somebody else has it.
#[tokio::test]
async fn a_username_given_up_since_is_not_signed() {
    for taken in [false, true] {
        let client = relay().await;
        let mut there = group_of(&client, &["ann", "dana"]).await;
        let mut dana = there.pop().unwrap();
        let mut ann = there.pop().unwrap();
        dana.renames(&client, "danae").await;
        ann.reads(&client).await;
        assert_eq!(ann.names(), ["ann", "danae"]);
        dana.renames(&client, "dora").await;
        if taken {
            devices(&client, &["danae"]).await;
        }
        assert_eq!(ann.signs_what_is_due(&client).await, 0, "taken: {taken}");
        assert_eq!(ann.names(), ["ann", "dana"], "what the list says");
        // The word of the second change arrives.
        ann.reads(&client).await;
        assert_eq!(ann.names(), ["ann", "dora"]);
        assert_eq!(ann.signs_what_is_due(&client).await, 1);
        dana.reads(&client).await;
        assert_eq!(dana.names(), ["ann", "dora"]);
    }
}

/// The admin changes their own username.
#[tokio::test]
async fn an_admin_who_changed_their_username_signs_it_in() {
    let client = relay().await;
    let mut devices = group_of(&client, &["ann", "bob"]).await;
    let mut bob = devices.pop().unwrap();
    let mut ann = devices.pop().unwrap();
    ann.renames(&client, "anna").await;
    assert_eq!(ann.signs_what_is_due(&client).await, 1);
    // The list alone tells bob, not her word.
    let mailbox = client.device_mailbox("bob", "0").unwrap();
    let inbox = client.fetch_inbox_as(&mut bob.account, &mailbox).await;
    for event in inbox.unwrap() {
        if matches!(event, InboundEvent::GroupRosterUpdate { .. }) {
            bob.history.apply(&event);
        }
    }
    assert_eq!(bob.names(), ["anna", "bob"]);
    let admin = bob.history.group_admin("g").unwrap();
    assert_eq!(admin.admin_identity_key, ann.key());
}

/// The admin's primary role moves from a phone to a tablet. Until the phone has seen that, it is
/// the admin; then it hands the group over, once, and signs nothing after. The tablet changes the
/// list from then on, and what ann wrote before is hers in everybody's thread.
#[tokio::test]
async fn an_admin_whose_primary_role_moved_stays_the_admin() {
    let client = relay().await;
    let mut devices = group_of(&client, &["ann", "bob", "dana"]).await;
    let mut dana = devices.pop().unwrap();
    let mut bob = devices.pop().unwrap();
    let mut phone = devices.pop().unwrap();
    let mut tablet = phone.links(&client).await;
    phone.writes(&client, "from the phone").await;
    bob.reads(&client).await;
    assert_eq!(phone.signs_what_is_due(&client).await, 0);
    let was = phone.key();
    phone.hands_the_primary_role_to(&client, &mut tablet).await;
    assert_eq!(phone.signs_what_is_due(&client).await, 0, "not known yet");
    let key = |d: &Device| d.history.admin_key("g", &d.key(), &d.signs(), "ann");
    assert!(matches!(key(&tablet), AdminKey::OnEarlier));
    assert_eq!(tablet.signs_what_is_due(&client).await, 0);

    let demoted = client
        .finish_primary_demotion(&phone.account, &mut phone.history)
        .await;
    assert!(demoted.unwrap());
    phone.id = phone.history.self_device_id();
    assert_eq!(phone.signs_what_is_due(&client).await, 1);
    assert_eq!(phone.signs_what_is_due(&client).await, 0);
    assert_eq!(key(&phone), AdminKey::OnPrimary);
    for d in [&mut bob, &mut dana, &mut tablet] {
        d.reads(&client).await;
        assert_eq!(
            d.members()[0],
            (
                "ann".into(),
                phone.history.self_primary_key().unwrap().into()
            )
        );
        let g = d.history.group("g").unwrap();
        assert_eq!(g.admin.as_ref().unwrap().epoch_seq, 1);
        assert!(
            !g.left && g.messages.iter().all(|m| !m.system),
            "{:?}",
            g.messages
        );
        assert!(g.messages.iter().all(|m| m.sender.as_ref() != Some(&was)));
    }
    assert_eq!(key(&tablet), AdminKey::Here);

    // The tablet takes dana out; everybody left has it so.
    let members: Vec<GroupMember> = tablet.group().members;
    let without: Vec<GroupMember> = members[..2].to_vec();
    let admin = tablet.history.group_admin("g").unwrap().clone();
    let epoch = client
        .group_membership_epoch(&tablet.account, &admin, "g", &without)
        .unwrap();
    tablet.history.hand_on_epoch(&epoch, now()).unwrap();
    tablet.tells(&client, usize::MAX).await;
    bob.reads(&client).await;
    phone.reads(&client).await;
    dana.reads(&client).await;
    assert_eq!(bob.members(), [member("ann", &tablet), member("bob", &bob)]);
    assert_eq!(phone.members(), bob.members());
    assert!(dana.history.group("g").unwrap().left);
    // The phone cannot sign for it any more, whatever it is asked to.
    let forged = client.group_membership_epoch(&phone.account, &admin, "g", &members);
    assert!(forged.is_err());
}

/// The phone signs the group over, and its app ends before anybody heard of that; it ends again
/// when one copy is out. The rest goes when it runs, and the tablet has the group then: the phone
/// could not sign it over a second time.
#[tokio::test]
async fn a_group_signed_over_gets_there_though_the_app_ended() {
    let client = relay().await;
    let mut devices = group_of(&client, &["ann", "bob", "dana"]).await;
    let mut dana = devices.pop().unwrap();
    let mut bob = devices.pop().unwrap();
    let mut phone = devices.pop().unwrap();
    let mut tablet = phone.links(&client).await;
    phone.hands_the_primary_role_to(&client, &mut tablet).await;
    let demoted = client
        .finish_primary_demotion(&phone.account, &mut phone.history)
        .await;
    assert!(demoted.unwrap());
    phone.id = phone.history.self_device_id();

    assert_eq!(phone.puts_down_what_is_due(&client).await, 1);
    phone.starts_again();
    assert_eq!(phone.puts_down_what_is_due(&client).await, 0);
    assert_eq!(phone.history.groups_to_tell(), ["g"]);
    phone.tells(&client, 1).await;
    phone.starts_again();
    phone.posts(&client, usize::MAX).await;
    for d in [&mut bob, &mut dana, &mut tablet] {
        d.reads(&client).await;
        let admin = d.history.group_admin("g").unwrap();
        assert_eq!(admin.epoch_seq, 1);
        let now = phone.history.self_primary_key();
        assert_eq!(Some(&*admin.admin_identity_key), now);
    }
    let (key, signs) = (tablet.key(), tablet.signs());
    let whose = tablet.history.admin_key("g", &key, &signs, "ann");
    assert_eq!(whose, AdminKey::Here);
}

/// ann makes the group on her linked tablet, which never was her primary device: nothing is handed
/// over, and the tablet goes on changing the list.
#[tokio::test]
async fn a_group_made_on_a_linked_device_stays_with_it() {
    let client = relay().await;
    let mut accounts = devices(&client, &["ann", "bob"]).await;
    let bob = accounts.pop().unwrap();
    let mut phone = accounts.pop().unwrap();
    let mut with = vec![phone.links(&client).await, bob];
    list_them(&mut with);
    let mut bob = with.pop().unwrap();
    let mut tablet = with.pop().unwrap();
    assert_eq!(tablet.signs_what_is_due(&client).await, 0);
    let key = tablet
        .history
        .admin_key("g", &tablet.key(), &tablet.signs(), "ann");
    assert_eq!(key, AdminKey::Here);

    bob.renames(&client, "bobby").await;
    // (They have no session yet: his word reaches her with his first message.)
    tablet.history.note_introduction(&bob.key(), "bobby");
    tablet.reads(&client).await;
    assert_eq!(tablet.names(), ["ann", "bobby"]);
    assert_eq!(tablet.signs_what_is_due(&client).await, 1);
    bob.reads(&client).await;
    let admin = bob.history.group_admin("g").unwrap();
    assert_eq!(
        (admin.epoch_seq, &admin.admin_identity_key),
        (1, &tablet.key())
    );
}
