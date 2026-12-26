//! For the tests of what a group is told: Alice (a phone and a laptop) in a group with Bob (a phone
//! and a laptop), and her contacts Carol and Dave, who can be added; and what each of their devices
//! makes of what the relay has for it.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use client_core::history::RosterDevice;
use client_core::multidevice::{ResolvedDevices, RosterUpdate};

use super::own_order_tests::{device, linked, Linked};
use super::queue::queue_tests::until;
use crate::call::group_test_mesh::{account, group_with};
use crate::*;

/// Somebody's device, as it was before anything was sent to it.
pub(super) struct Theirs {
    pub(super) who: &'static str,
    pub(super) row: RosterDevice,
    pub(super) mailbox: String,
    key: String,
    signing: String,
    /// Its vault, and what opens it.
    sealed: Sealed,
}

/// The name of a device's owner, and which of their devices it is.
pub(super) type Which = (&'static str, usize);

pub(super) struct Circle {
    pub(super) t: Linked,
    pub(super) group_id: String,
    first: client_core::GroupMembershipEpoch,
    pub(super) devices: Vec<Theirs>,
    /// Devices of Bob's beside those.
    pub(super) bobs_more: std::sync::Mutex<Vec<RosterDevice>>,
}

type Sealed = (Vec<u8>, Vec<u8>);

fn sealed(account: &Account) -> Sealed {
    let key = account.seal_key_bytes();
    (key.to_vec(), account.reseal().unwrap())
}

pub(super) async fn circle() -> Circle {
    let t = linked();
    let mut devices = Vec::new();
    {
        let laptop = t.linked.lock().await;
        devices.push(Theirs {
            who: "alice",
            row: t.devices[1].clone(),
            mailbox: t.linked_mailbox.clone(),
            key: laptop.ratchet_ref().identity_key(),
            signing: laptop.ratchet_ref().signing_key(),
            sealed: sealed(&laptop),
        });
    }
    for (who, n) in [("bob", 2), ("carol", 1), ("dave", 1)] {
        for i in 0..n {
            let mut theirs = account(who);
            let id = match i {
                0 => client_core::PRIMARY_DEVICE_ID.to_string(),
                _ => client_core::callstate::random_call_id(),
            };
            let bundle = theirs.ratchet().create_bundle();
            let mut s = t.inner.lock().await;
            let alice = s.account.as_mut().unwrap();
            alice.ratchet().establish_outbound(&bundle).unwrap();
            let key = theirs.ratchet_ref().identity_key();
            devices.push(Theirs {
                who,
                row: device(&id, &key),
                mailbox: t.client.device_mailbox(who, &id).unwrap(),
                key,
                signing: theirs.ratchet_ref().signing_key(),
                sealed: sealed(&theirs),
            });
        }
    }
    let key_of = |who: &str| devices.iter().find(|d| d.who == who).unwrap().key.clone();
    let bob = key_of("bob");
    let mut s = t.inner.lock().await;
    let alice = s.account.as_ref().unwrap();
    let g = group_with(alice, &[("bob", &bob)], 45);
    let signing = alice.ratchet_ref().signing_key();
    s.history.know_this_device(&t.alice_key, &signing);
    s.history.adopt_group_epoch(&g.epoch);
    s.history.set_group_name(&g.group_id, "the group");
    for who in ["bob", "carol", "dave"] {
        s.history.pin_contact(who, &key_of(who), true);
    }
    s.persist().unwrap();
    drop(s);
    let c = Circle {
        t,
        group_id: g.group_id,
        first: g.epoch,
        devices,
        bobs_more: Default::default(),
    };
    c.known_to(&c.t.client);
    c
}

/// Somebody on `devices`, as a verified resolve made just now gives them.
pub(super) fn resolved(devices: &[RosterDevice]) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = devices[0].identity_key.clone();
    let found = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: Some(1),
        devices: devices.to_vec(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 1,
        primary_key,
        devices: devices.to_vec(),
    };
    (found, update)
}

impl Circle {
    /// `client` knows everybody's devices, as the log has them now.
    pub(super) fn known_to(&self, client: &Client) {
        client.keep_resolve_for_tests("alice", resolved(&self.t.devices));
        for who in ["bob", "carol", "dave"] {
            let its = self.devices.iter().filter(|d| d.who == who);
            let mut rows: Vec<RosterDevice> = its.map(|d| d.row.clone()).collect();
            if who == "bob" {
                rows.extend(self.bobs_more.lock().unwrap().iter().cloned());
            }
            client.keep_resolve_for_tests(who, resolved(&rows));
        }
    }

    /// `doing`, with everybody's devices known for as long as it takes.
    pub(super) async fn with<T>(&self, doing: impl Future<Output = T>) -> T {
        let keep = async {
            loop {
                self.known_to(&self.t.client);
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        tokio::select! {
            biased;
            () = keep => unreachable!(),
            done = doing => done,
        }
    }

    pub(super) fn device(&self, (who, n): Which) -> &Theirs {
        self.devices.iter().filter(|d| d.who == who).nth(n).unwrap()
    }

    /// What `which` device makes of `posted`: it opens what is in its mailbox in that order. The
    /// very same envelope again is a repeat, which the relay hands out once.
    pub(super) fn reads(&self, which: Which, posted: &[serde_json::Value]) -> Reads {
        let its = self.device(which);
        let mut account = unlock_with_seal_key(&its.sealed.0, &its.sealed.1).unwrap();
        let mut history = History::new();
        match which.0 {
            "alice" => {
                let rows = self.t.devices.clone();
                history
                    .pin_roster("alice", 0, 1, &self.t.alice_key, rows)
                    .unwrap();
                history.set_self_device(&its.row.device_id, false);
                history.set_self_primary_key(&self.t.alice_key);
            }
            _ => history.know_this_device(&self.device((which.0, 0)).key, &its.signing),
        }
        history.set_request_prefs(false, true);
        if ["alice", "bob"].contains(&which.0) {
            history.adopt_group_epoch(&self.first);
            history.set_group_name(&self.group_id, "the group");
        }
        let (mut events, mut seen) = (Vec::new(), Vec::new());
        let its = posted.iter().filter(|e| e["to"] == *its.mailbox.as_str());
        for envelope in its {
            if seen.contains(&envelope) {
                continue;
            }
            seen.push(envelope);
            let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
            match client_core::decode_frame(&frame, &mut account) {
                client_core::Decoded::Event { event, .. } => {
                    history.apply(&event);
                    events.push(event);
                }
                other => panic!(
                    "{which:?} cannot open its envelope {}: {other:?}",
                    seen.len()
                ),
            }
        }
        Reads {
            account,
            history,
            events,
        }
    }

    /// What `which` device makes of what the relay has by now.
    pub(super) fn has(&self, which: Which) -> Reads {
        self.reads(which, &self.t.asked.posted.lock().unwrap())
    }

    /// From here on, each moment a kill of Alice's phone can come at, just before a step of a write:
    /// a copy of its files, and how much the relay had.
    pub(super) async fn moments(&self) -> Moments {
        let dir = self.t.inner.lock().await.data_dir.clone();
        let moments = Moments::default();
        let (posted, list) = (self.t.asked.posted.clone(), moments.clone());
        // (Numbered apart from the list: that is taken while the last write may be under way.)
        let n = std::sync::atomic::AtomicUsize::new(0);
        crate::privfile::steps::look(&dir.clone(), move || {
            let mut moments = list.lock().unwrap();
            let n = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let to = dir.with_extension(format!("at{n}"));
            std::fs::create_dir_all(&to).unwrap();
            for file in std::fs::read_dir(&dir).unwrap() {
                let file = file.unwrap();
                std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
            }
            // (Counted after: what is posted while the files are copied, was from them.)
            let had = posted.lock().unwrap().len();
            moments.push((to, had));
        });
        moments
    }

    /// Wait until everybody in the group has been told everything, and the relay has it.
    pub(super) async fn told(&self) {
        self.with(quiet(&self.t.inner)).await;
    }
}

/// See [`Circle::moments`].
pub(super) type Moments = Arc<std::sync::Mutex<Vec<(PathBuf, usize)>>>;

/// Wait until nothing is left to be told, sent or posted.
pub(super) async fn quiet(inner: &Arc<Mutex<Session>>) {
    until("everything told", async || {
        let s = inner.lock().await;
        let h = &s.history;
        let ours = !h.note_news_waits(); // what our own other devices are told beside it
        ours && h.groups_to_tell().is_empty() && h.unsent().is_empty() && h.outbox_is_empty()
    })
    .await;
}

pub(super) struct Reads {
    pub(super) account: Account,
    pub(super) history: History,
    pub(super) events: Vec<InboundEvent>,
}

/// What a device shows of a group, however it came to: `mine` is the key our own marks are
/// kept under there.
pub(super) fn view(h: &History, group_id: &str, alice_key: &str, alices: bool) -> String {
    let Some(g) = h.group(group_id) else {
        return "no such group".into();
    };
    let messages = g.messages.iter().filter(|m| !m.system).map(|m| {
        let reactions = m.reactions.iter().map(|r| {
            let by = match r.reactor.as_str() {
                "" if alices => alice_key,
                key => key,
            };
            format!(
                "{}{}",
                r.emoji,
                (by == alice_key).then_some("!").unwrap_or("?")
            )
        });
        let reactions: String = reactions.collect();
        let marks = (m.edited, m.pinned);
        format!("[{} {marks:?} {reactions}]", m.body)
    });
    let messages: String = messages.collect();
    let mut members: Vec<&str> = g.members.iter().map(|m| m.username.as_str()).collect();
    members.sort();
    format!(
        "{} {members:?} timer {:?} picture {} {messages}",
        g.name,
        g.disappearing_secs,
        g.avatar.as_deref().map_or(0, str::len),
    )
}

/// `doing`, with everybody's devices known to `client` for as long as it takes.
pub(super) async fn known<T>(c: &Circle, client: &Client, doing: impl Future<Output = T>) -> T {
    let keep = async {
        loop {
            c.known_to(client);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        biased;
        () = keep => unreachable!(),
        done = doing => done,
    }
}

/// Alice's phone as it starts from the files in `dir`, with nothing waiting for it at the relay.
pub(super) async fn started(c: &Circle, dir: &Path) -> Arc<Mutex<Session>> {
    let was = c.t.inner.lock().await;
    let mut s = Session {
        data_dir: dir.to_path_buf(),
        client: Some(c.t.asked.client()),
        multi_device: was.multi_device,
        prefs: was.prefs.clone(),
        ..Session::default()
    };
    let seal = was.account.as_ref().unwrap().seal_key_bytes();
    let vault = std::fs::read(s.vault_path()).unwrap();
    let account = unlock_with_seal_key(&seal, &vault).unwrap();
    s.history = s.read_history(&account);
    s.account = Some(account);
    crate::delivery_link::all_is_read_for_tests(&mut s);
    Arc::new(Mutex::new(s))
}
