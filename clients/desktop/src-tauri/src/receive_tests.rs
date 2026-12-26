//! What comes in, over a real delivery socket: saved in a few writes, acknowledged after that,
//! and wherever the process dies nothing is lost, nothing is there twice, and nobody is told of
//! a broken session.

use std::sync::Mutex as StdMutex;

use super::*;
use crate::call::group_test_mesh::{account, room_recorder, Asked};
use crate::cmd::queue::queue_tests::until;
use crate::privfile::counted::writes_in;

/// Alice's device, and Bob who writes to it.
struct Two {
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    asked: Asked,
    bob: Account,
    bob_key: String,
    alice_key: String,
    stop: tokio::sync::watch::Sender<bool>,
    stopped: tokio::sync::watch::Receiver<bool>,
}

fn two() -> Two {
    let (client, asked) = room_recorder();
    asked.mail.open();
    let (mut alice, mut bob) = (account("alice"), account("bob"));
    let key = |a: &Account| a.ratchet_ref().identity_key();
    let (alice_key, bob_key) = (key(&alice), key(&bob));
    let bundle = alice.ratchet().create_bundle();
    bob.ratchet().establish_outbound(&bundle).unwrap();
    let mut s = Session {
        client: Some(client.clone()),
        data_dir: std::env::temp_dir().join(format!(
            "sona-receive-{}-{}",
            std::process::id(),
            client_core::callstate::random_call_id()
        )),
        ..Session::default()
    };
    s.history.pin_contact("bob", &bob_key, true);
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.account = Some(alice);
    s.persist().unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    Two {
        inner: Arc::new(Mutex::new(s)),
        client,
        asked,
        bob,
        bob_key,
        alice_key,
        stop,
        stopped,
    }
}

impl Two {
    fn alice(&self) -> Contact {
        contact_for("alice", &self.alice_key)
    }

    /// A message of Bob's, sealed.
    fn says(&mut self, text: &str) -> client_core::Envelope {
        let to = self.alice();
        self.client
            .prepare_message_replying(&mut self.bob, &to, text, None, None, false)
            .unwrap()
            .envelope
    }

    fn types(&mut self) -> client_core::Envelope {
        let to = self.alice();
        let mut signal = self
            .client
            .prepare_typing_fanout(&mut self.bob, &History::new(), &to, true)
            .unwrap();
        signal.remove(0)
    }

    fn calls(&mut self) -> client_core::Envelope {
        let to = self.alice();
        let (now, id) = (now_secs(), client_core::callstate::random_call_id);
        let ticket = client_core::call::CallTicket::mint();
        self.client
            .prepare_call_offer_v2(
                &mut self.bob,
                &to,
                &id(),
                &id(),
                &ticket.call_id,
                &ticket.key_b64,
                now,
                now + 45,
                now + 60,
                client_core::PRIMARY_DEVICE_ID,
                "",
            )
            .unwrap()
    }

    /// As an unlock does.
    fn listen(&self) {
        let (inner, client) = (self.inner.clone(), self.client.clone());
        drop(spawn_delivery_loop(
            inner,
            client,
            self.stopped.clone(),
            None,
            None,
            false,
        ));
    }

    async fn acked(&self, n: usize) {
        until("acknowledged", async || self.asked.mail.acked().len() >= n).await;
    }

    async fn shown(&self) -> Vec<String> {
        let s = self.inner.lock().await;
        bodies(&s.history, &self.bob_key)
    }

    async fn dir(&self) -> PathBuf {
        self.inner.lock().await.data_dir.clone()
    }
}

impl Drop for Two {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

fn bodies(h: &History, peer: &str) -> Vec<String> {
    let thread = h.messages(peer).iter();
    thread
        .filter(|m| !m.system)
        .map(|m| m.body.clone())
        .collect()
}

fn frame(envelope: &client_core::Envelope) -> String {
    serde_json::json!({ "type": "message", "envelope": envelope }).to_string()
}

/// A night's messages: written in a few writes, all acknowledged and there in order, and
/// answered with a few receipts that name every one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backlog_is_saved_and_acknowledged_in_a_few_batches() {
    let mut t = two();
    let texts: Vec<String> = (0..100).map(|i| format!("m{i}")).collect();
    let mut ids = Vec::new();
    for text in &texts {
        let envelope = t.says(text);
        ids.push(envelope.msg_id.clone());
        t.asked.mail.put(&envelope);
    }
    let before = writes_in(&t.dir().await);
    t.listen();
    t.acked(100).await;
    assert_eq!(t.asked.mail.acked(), ids);
    assert_eq!(t.shown().await, texts);
    let bobs = |posted: &[serde_json::Value], bob: &mut Account| -> Vec<Vec<String>> {
        let opened = posted.iter().map(|e| {
            let frame = serde_json::json!({ "type": "message", "envelope": e }).to_string();
            match client_core::decode_frame(&frame, bob) {
                client_core::Decoded::Event {
                    event:
                        InboundEvent::Receipt {
                            ids, seen: false, ..
                        },
                    ..
                } => ids,
                other => panic!("{other:?}"),
            }
        });
        opened.collect()
    };
    let mut receipts = Vec::new();
    until("receipts for all", async || {
        let new = t.asked.posted.lock().unwrap().split_off(0);
        receipts.extend(bobs(&new, &mut t.bob));
        receipts.iter().map(Vec::len).sum::<usize>() >= 100
    })
    .await;
    assert!(receipts.len() <= 20, "{} receipts", receipts.len());
    assert_eq!(receipts.concat(), ids);
    // (Read in as many pieces as the socket has them: three at best.)
    let writes = writes_in(&t.dir().await) - before;
    println!("{} receipts, {writes} writes", receipts.len());
    assert!(writes <= 30, "{writes} writes for a hundred messages");
}

/// Typing signals are not written for: they show, and are acknowledged with the next thing that
/// is written — by itself after a moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_waits_for_something_to_be_saved_with() {
    let mut t = two();
    t.listen();
    let hello = t.says("hello");
    t.asked.mail.put(&hello);
    t.acked(1).await;
    let dir = t.dir().await;
    let before = writes_in(&dir);
    for _ in 0..8 {
        let signal = t.types();
        t.asked.mail.put(&signal);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    t.acked(9).await;
    let writes = writes_in(&dir) - before;
    assert!(writes <= 4, "{writes} writes for eight typing signals");
    assert_eq!(t.shown().await, ["hello"]);
}

/// Somebody who only knocks sets no timer, and leaves no conversation behind with a line about one;
/// a contact's change is told in the thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timer_of_somebody_who_only_knocks_leaves_nothing() {
    for contact in [false, true] {
        let mut t = two();
        if !contact {
            t.inner.lock().await.history.remove_contact("bob");
        }
        let to = t.alice();
        for (name, key) in [("alice", &t.alice_key), ("bob", &t.bob_key)] {
            let devices = vec![client_core::history::RosterDevice {
                device_id: client_core::PRIMARY_DEVICE_ID.into(),
                identity_key: key.clone(),
                signing_key: String::new(),
            }];
            let found = client_core::multidevice::ResolvedDevices {
                primary_key: key.clone(),
                roster_seq: Some(1),
                devices: devices.clone(),
                proven: Vec::new(),
            };
            let update = client_core::multidevice::RosterUpdate::Verified {
                binding_seq: 0,
                seq: 1,
                primary_key: key.clone(),
                devices,
            };
            t.client.keep_resolve_for_tests(name, (found, update));
        }
        let mut bobs = History::new();
        let timer = (t.client).prepare_timer_fanout(&mut t.bob, &mut bobs, &to, Some(60));
        let timer = timer.await.unwrap().immediate.remove(0);
        t.listen();
        t.asked.mail.put(&timer);
        t.acked(1).await;
        let s = t.inner.lock().await;
        assert_eq!(s.history.timer(&t.bob_key).is_some(), contact);
        let lines = s.history.messages(&t.bob_key).len();
        assert_eq!(lines, usize::from(contact));
    }
}

/// The disk will not take it: nothing is acknowledged, nor said to have been delivered. Once it
/// does, everything is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_not_saved_is_not_acknowledged() {
    let mut t = two();
    let beside = crate::privfile::beside(&t.inner.lock().await.history_path());
    std::fs::create_dir(&beside).unwrap();
    t.listen();
    let hello = t.says("hello");
    t.asked.mail.put(&hello);
    until("shown", async || t.shown().await == ["hello"]).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(t.asked.mail.acked().is_empty());
    assert!(t.asked.posted.lock().unwrap().is_empty(), "no receipt");
    std::fs::remove_dir(&beside).unwrap();
    t.acked(1).await;
    until("told that it is here", async || {
        t.asked.posted.lock().unwrap().len() == 1
    })
    .await;
}

/// The socket dies before the acknowledgement is heard: the relay hands the message out again.
/// It is there once, and acknowledged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_comes_again_is_acknowledged_again() {
    let mut t = two();
    t.listen();
    t.asked.mail.lose_acks(true);
    for text in ["one", "two"] {
        let envelope = t.says(text);
        t.asked.mail.put(&envelope);
    }
    until("shown", async || t.shown().await == ["one", "two"]).await;
    t.asked.mail.lose_acks(false);
    t.asked.mail.cut();
    until("another socket", async || t.asked.mail.sockets() > 1).await;
    t.acked(2).await;
    assert_eq!(t.shown().await, ["one", "two"]);
}

/// A call among messages: what came before it is taken with it, what came after is not, so the
/// call finds the thread as it was.
#[tokio::test]
async fn a_calls_signal_ends_a_batch() {
    let mut t = two();
    let came = [
        t.says("before"),
        t.types(),
        t.calls(),
        t.says("after"),
        t.types(),
    ];
    let last = t.types();
    let mut frames: VecDeque<String> = came.iter().map(frame).collect();
    let mut s = t.inner.lock().await;
    let first = take(&mut s, &t.client, &mut frames).unwrap();
    assert_eq!((first.acks.len(), frames.len()), (3, 2));
    assert!(first.at_once && first.after.last().unwrap().call_signal.is_some());
    // However busy the disk is: the write it waits for is not held back.
    s.saved.pause(Duration::from_secs(3600)).await;
    assert_eq!(bodies(&s.history, &t.bob_key), ["before"]);
    let rest = take(&mut s, &t.client, &mut frames).unwrap();
    assert_eq!((rest.acks.len(), frames.len()), (2, 0));
    assert!(rest.at_once, "a message is in it");
    assert_eq!(bodies(&s.history, &t.bob_key), ["before", "after"]);
    // Nothing but typing: no hurry.
    frames.push_back(frame(&last));
    let typing = take(&mut s, &t.client, &mut frames).unwrap();
    assert!(!typing.at_once && typing.change.is_some());
}

/// The page hears which conversation has something new in it, and nothing of a typing signal but
/// the event of its own that has always said so.
#[tokio::test]
async fn the_page_hears_which_conversation_is_new() {
    let mut t = two();
    let (types, says, calls) = (t.types(), t.says("hello"), t.calls());
    let mut s = t.inner.lock().await;
    let mut taken = |envelope| {
        let mut frames = VecDeque::from([frame(envelope)]);
        take(&mut s, &t.client, &mut frames).unwrap()
    };
    let typing = taken(&types);
    assert_eq!(typing.shows, News::default());
    assert!(typing.after[0].typing.is_some());
    assert_eq!(taken(&says).shows, News::of(&t.bob_key));
    assert_eq!(taken(&calls).shows, News::Anything);
}

/// A moment the process could have died at: its files, and what the relay still held then.
type Moment = (PathBuf, Vec<String>);

/// Messages, typing, ticks and a call come in while the user writes, reads and locks nothing;
/// and the process dies — just before each step of each write, and at each acknowledgement. What
/// is on the disk then, with what the relay hands out again, is every message once, in order;
/// and none of them is taken for the sign of a broken session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_at_any_moment_loses_nothing_and_shows_nothing_twice() {
    let mut t = two();
    let dir = t.dir().await;
    let moments: Arc<StdMutex<Vec<Moment>>> = Arc::default();
    let snap = {
        let (dir, mail, moments) = (dir.clone(), t.asked.mail.clone(), moments.clone());
        move || {
            // (What was acknowledged is heard by now.)
            std::thread::sleep(Duration::from_millis(15));
            let mut moments = moments.lock().unwrap();
            let to = dir.with_extension(format!("at{}", moments.len()));
            std::fs::create_dir_all(&to).unwrap();
            for file in std::fs::read_dir(&dir).unwrap() {
                let file = file.unwrap();
                std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
            }
            moments.push((to, mail.held()));
        }
    };
    crate::privfile::steps::look(&dir, snap);
    t.listen();
    let mut said = Vec::new();
    // How many had been handed to the relay by each moment.
    let mut given = Vec::new();
    for round in 0..12 {
        for i in 0..round % 4 + 1 {
            let typing = t.types();
            t.asked.mail.put(&typing);
            let text = format!("m{round}.{i}");
            let envelope = t.says(&text);
            said.push(text);
            given.push((moments.lock().unwrap().len(), said.len()));
            t.asked.mail.put(&envelope);
        }
        let (inner, bob) = (t.inner.clone(), t.bob_key.clone());
        match round % 3 {
            0 => drop(cmd::chat::set_typing_inner(&inner, "bob".into(), bob, true).await),
            1 => drop(cmd::receipts::mark_seen_first(&inner, "bob".into(), bob).await),
            _ => inner.lock().await.persist().unwrap(),
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    until("everything acknowledged", async || {
        t.asked.mail.held().is_empty()
    })
    .await;
    assert_eq!(t.shown().await, said);
    let _ = t.stop.send(true);
    let seal = t
        .inner
        .lock()
        .await
        .account
        .as_ref()
        .unwrap()
        .seal_key_bytes();
    let moments = std::mem::take(&mut *moments.lock().unwrap());
    println!("{} moments, {} messages", moments.len(), said.len());
    // (How many there are is up to the disk: writes that wait for one another are one.)
    assert!(moments.len() > 20, "{}", moments.len());
    let mut again = 0;
    for (at, (dir, held)) in moments.into_iter().enumerate() {
        let mut s = Session {
            data_dir: dir.clone(),
            client: Some(t.client.clone()),
            ..Session::default()
        };
        let vault = std::fs::read(s.vault_path()).unwrap();
        let account = unlock_with_seal_key(&seal, &vault).unwrap();
        s.history = s.read_history(&account);
        s.account = Some(account);
        let had = bodies(&s.history, &t.bob_key).len();
        let mut frames: VecDeque<String> = held.into();
        again += frames.len();
        while !frames.is_empty() {
            let taken = take(&mut s, &t.client, &mut frames).unwrap();
            assert!(!taken.undecryptable, "at {at}: a repeat taken for a loss");
        }
        let now = bodies(&s.history, &t.bob_key);
        assert_eq!(now, said[..now.len()], "at {at}: lost, or out of order");
        let owed = given.iter().filter(|(when, _)| *when < at).map(|g| g.1);
        assert!(
            now.len() >= owed.max().unwrap_or(0),
            "at {at}: {had} -> {now:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    assert!(again > 0);
}

/// Somebody blocked does not ring here, whichever of their devices calls; nor does it say so.
#[tokio::test]
async fn a_blocked_contacts_other_device_does_not_ring() {
    for blocked in [false, true] {
        let mut t = two();
        let call = t.calls();
        let frame = serde_json::json!({ "type": "message", "envelope": call }).to_string();
        let device = |id: &str, key: &str| client_core::history::RosterDevice {
            device_id: id.into(),
            identity_key: key.into(),
            signing_key: String::new(),
        };
        // Bob is known by his phone, and it is his laptop that calls.
        let devices = vec![
            device(client_core::PRIMARY_DEVICE_ID, "bob's phone"),
            device(&"cc".repeat(16), &t.bob_key),
        ];
        let mut s = t.inner.lock().await;
        s.history.pin_contact("bob", "bob's phone", false);
        s.history
            .pin_roster("bob", 0, 1, "bob's phone", devices)
            .unwrap();
        assert_eq!(s.history.attribute_device(&t.bob_key), "bob's phone");
        s.history
            .with_contact_mut("bob", |pin| pin.blocked = blocked);
        let mut frames = VecDeque::from([frame]);
        let taken = take(&mut s, &t.client, &mut frames).unwrap();
        assert_eq!(taken.acks, [call.msg_id]);
        assert_eq!(taken.after[0].call_signal.is_none(), blocked);
        assert!(!blocked || taken.receipts.is_empty());
    }
}

/// Bob writes from another device than he is known by, and the relay cannot be asked whether it
/// is his just then. What he wrote waits, unseen — not for his next message, but for the next
/// connection: then it is there, once, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_waits_for_a_name_is_looked_at_again_when_the_connection_is_back() {
    use client_core::multidevice::{ResolvedDevices, RosterUpdate};
    use std::sync::atomic::Ordering::SeqCst;
    let mut t = two();
    let phone = crypto_core::ratchet::RatchetEngine::new().identity_key();
    let device = |id: &str, key: &str| client_core::history::RosterDevice {
        device_id: id.into(),
        identity_key: key.into(),
        signing_key: format!("{key}-signs"),
    };
    let devices = vec![
        device(client_core::PRIMARY_DEVICE_ID, &t.bob_key),
        device(&"b0".repeat(16), &phone),
    ];
    let moved = ResolvedDevices {
        primary_key: t.bob_key.clone(),
        roster_seq: Some(1),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq: 1,
        primary_key: t.bob_key.clone(),
        devices,
    };
    {
        let mut s = t.inner.lock().await;
        s.history = History::new();
        s.history.pin_contact("bob", &phone, true);
        s.history.apply_resolved("bob", &moved, &update).unwrap();
    }
    t.asked.kt_silent.store(true, SeqCst);
    let texts = ["one", "two", "three"];
    for text in texts {
        let envelope = t.says(text);
        t.asked.mail.put(&envelope);
    }
    t.listen();
    t.acked(3).await;
    let waiting = async || {
        let s = t.inner.lock().await;
        let held = s.history.waiting_for("bob").count();
        (held, s.attr_inflight.is_empty())
    };
    until("asked in vain", async || {
        t.asked.kt_refused.load(SeqCst) > 0 && waiting().await == (3, true)
    })
    .await;
    assert!(bodies(&t.inner.lock().await.history, &phone).is_empty());
    // It can be asked now, and it is him.
    t.asked.kt_silent.store(false, SeqCst);
    let shown = async || bodies(&t.inner.lock().await.history, &phone);
    {
        let mut s = t.inner.lock().await;
        let change = s.history.parted_contact("bob").expect("not known yet");
        s.history.note_handed_on(&change.from, &change.to);
    }
    t.asked.mail.cut();
    until("shown", async || shown().await.len() >= 3).await;
    assert_eq!(shown().await, texts);
    assert_eq!(waiting().await.0, 0);
    // Another connection has nothing to look at.
    let sockets = t.asked.mail.sockets();
    t.asked.mail.cut();
    until("connected", async || t.asked.mail.sockets() > sockets).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(shown().await, texts);
}
