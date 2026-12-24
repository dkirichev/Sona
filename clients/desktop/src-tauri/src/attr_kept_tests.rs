//! What waits for a name to be looked up, over a real delivery socket and on a real disk:
//! wherever the process dies nothing of it is lost, and nothing is there twice.

use std::collections::VecDeque;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Mutex as StdMutex;

use client_core::history::{Change, RosterDevice};
use client_core::multidevice::RosterUpdate;

use super::*;
use crate::call::group_test_mesh::{account, room_recorder, Asked};
use crate::cmd::queue::queue_tests::until;
use crate::privfile::counted::writes_in;

type Found = (ResolvedDevices, RosterUpdate);

/// A verified resolve, `seq` its roster's, of an account with these devices, the first its
/// primary.
fn roster(seq: u64, keys: &[&str]) -> Found {
    let device = |(n, key): (usize, &&str)| RosterDevice {
        device_id: match n {
            0 => client_core::PRIMARY_DEVICE_ID.into(),
            n => format!("{n:032x}"),
        },
        identity_key: key.to_string(),
        signing_key: format!("{key}-signs"),
    };
    let devices: Vec<_> = keys.iter().enumerate().map(device).collect();
    let resolved = ResolvedDevices {
        primary_key: keys[0].to_string(),
        roster_seq: Some(seq),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq: 0,
        seq,
        primary_key: keys[0].to_string(),
        devices,
    };
    (resolved, update)
}

/// Alice's device.
struct Alice {
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    asked: Asked,
    key: String,
    stop: tokio::sync::watch::Sender<bool>,
    stopped: tokio::sync::watch::Receiver<bool>,
}

/// A contact of hers, whom she knows by their phone, at the laptop they linked since.
struct Laptop {
    name: String,
    phone: String,
    account: Account,
    history: History,
    alice: Contact,
    /// What they did so far: each message's words, `None` once deleted.
    thread: Vec<Vec<String>>,
    ids: Vec<String>,
}

fn alice() -> Alice {
    let (client, asked) = room_recorder();
    asked.mail.open();
    let account = account("alice");
    let key = account.ratchet_ref().identity_key();
    let s = Session {
        client: Some(client.clone()),
        data_dir: std::env::temp_dir().join(format!(
            "sona-kept-{}-{}",
            std::process::id(),
            client_core::callstate::random_call_id()
        )),
        account: Some(account),
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.persist().unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    Alice {
        inner: Arc::new(Mutex::new(s)),
        client,
        asked,
        key,
        stop,
        stopped,
    }
}

impl Alice {
    /// `name` is a contact, whose new laptop she was not told of. The relay would say so.
    async fn knows(&self, name: &str) -> Laptop {
        let mut account = account(name);
        let phone = format!("{name}'s phone");
        let mut s = self.inner.lock().await;
        let bundle = s.account.as_mut().unwrap().ratchet().create_bundle();
        account.ratchet().establish_outbound(&bundle).unwrap();
        s.history.pin_contact(name, &phone, true);
        let before = roster(0, &[&phone]);
        s.history
            .apply_resolved(name, &before.0, &before.1)
            .unwrap();
        let laptop = account.ratchet_ref().identity_key();
        self.client
            .keep_resolve_for_tests(name, roster(1, &[&phone, &laptop]));
        s.persist().unwrap();
        Laptop {
            name: name.into(),
            phone,
            account,
            history: History::new(),
            alice: contact_for("alice", &self.key),
            thread: vec![Vec::new()],
            ids: Vec::new(),
        }
    }

    /// Two names on one contact's key, the older never looked up: the next look at any name asks
    /// about it too. Such a look can be made to take its time.
    async fn has_to_ask_about(&self, name: &str) {
        let mut s = self.inner.lock().await;
        let (key, other) = (format!("{name}-key"), format!("{name}-2"));
        s.history.pin_contact(name, &key, true);
        s.history.pin_contact(&other, &key, false);
        let found = roster(0, &[&key, &format!("{name}-laptop")]);
        s.history
            .apply_resolved(&other, &found.0, &found.1)
            .unwrap();
    }

    /// As an unlock does.
    fn listen(&self) {
        drop(spawn_delivery_loop(
            self.inner.clone(),
            self.client.clone(),
            self.stopped.clone(),
            None,
            None,
            false,
        ));
    }

    async fn acked(&self, n: usize) {
        until("acknowledged", async || self.asked.mail.acked().len() >= n).await;
    }

    async fn dir(&self) -> PathBuf {
        self.inner.lock().await.data_dir.clone()
    }

    async fn seal_key(&self) -> Vec<u8> {
        let s = self.inner.lock().await;
        s.account.as_ref().unwrap().seal_key_bytes().to_vec()
    }

    /// A process that starts with what is in `dir`, and unlocks.
    fn started_with(&self, dir: &std::path::Path, seal: &[u8]) -> Session {
        let mut s = Session {
            data_dir: dir.to_path_buf(),
            client: Some(self.client.clone()),
            ..Session::default()
        };
        let vault = std::fs::read(s.vault_path()).unwrap();
        let account = unlock_with_seal_key(seal, &vault).unwrap();
        s.history = s.read_history(&account);
        s.account = Some(account);
        s
    }
}

impl Drop for Alice {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

impl Laptop {
    fn now(&self) -> Vec<String> {
        self.thread.last().unwrap().clone()
    }

    fn says(&mut self, text: &str) -> client_core::Envelope {
        let client = Client::new("http://127.0.0.1:1", "ws://127.0.0.1:1", "");
        let sealed = client
            .prepare_message_replying(&mut self.account, &self.alice, text, None, None, false)
            .unwrap()
            .envelope;
        self.ids.push(sealed.msg_id.clone());
        let mut thread = self.now();
        thread.push(text.into());
        self.thread.push(thread);
        sealed
    }

    /// Their message `text` reads `better` now, or is deleted.
    fn changes(&mut self, text: &str, better: Option<&str>) -> client_core::Envelope {
        let mut thread = self.now();
        let at = thread.iter().position(|t| t == text).unwrap();
        let id = &self.ids[at];
        let change = match better {
            Some(better) => {
                thread[at] = better.into();
                Change::edit(id, better)
            }
            None => {
                thread.remove(at);
                Change::delete(id)
            }
        };
        if better.is_none() {
            self.ids.remove(at);
        }
        self.thread.push(thread);
        let client = Client::new("http://127.0.0.1:1", "ws://127.0.0.1:1", "");
        client
            .say_change(
                &mut self.account,
                &mut self.history,
                &self.alice,
                change,
                false,
            )
            .unwrap();
        let mut sealed = self.history.outbox_due(u64::MAX);
        assert_eq!(sealed.len(), 1);
        self.history.outbox_ack(&sealed[0]);
        sealed.remove(0)
    }

    fn shown_to(&self, s: &Session) -> Vec<String> {
        let thread = s.history.messages(&self.phone).iter();
        let thread = thread.filter(|m| !m.system);
        thread.map(|m| m.body.clone()).collect()
    }
}

/// A moment the process could have died at: its files, and what the relay still held then.
type Moment = (PathBuf, Vec<String>);

/// Three contacts, one after the other, write from laptops nobody told Alice of, change what
/// they wrote and delete some; while the look at whose laptop it is takes its time, more comes.
/// The process dies just before any step of any write: before what came is on the disk, before
/// it is acknowledged, in the middle of the look, before what the look found is on the disk.
/// Started again with what is on the disk, and with what the relay hands out again, everything
/// is there, once, in order, as it was last changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kill_at_any_moment_of_a_look_loses_nothing_and_shows_nothing_twice() {
    let t = alice();
    let mut laptops = Vec::new();
    for name in ["carol", "dora", "emil"] {
        laptops.push(t.knows(name).await);
    }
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
                if file.file_type().unwrap().is_file() {
                    std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
                }
            }
            moments.push((to, mail.held()));
        }
    };
    crate::privfile::steps::look(&dir, snap);
    t.listen();
    // How much each had done by which moment.
    let mut given: Vec<(usize, usize, usize)> = Vec::new();
    let mut sent = 0;
    for (who, laptop) in laptops.iter_mut().enumerate() {
        let ask = format!("dave{who}");
        t.has_to_ask_about(&ask).await;
        t.asked.hold_kt_reads(Some(&ask));
        for step in 0..9 {
            let envelope = match step {
                0 | 1 | 2 | 4 | 6 | 8 => laptop.says(&format!("m{step}")),
                3 => laptop.changes("m1", Some("m1, edited")),
                5 => laptop.changes("m0", None),
                _ => laptop.changes("m4", Some("m4, edited")),
            };
            given.push((moments.lock().unwrap().len(), who, laptop.thread.len() - 1));
            t.asked.mail.put(&envelope);
            sent += 1;
            if step == 2 {
                until("asked", async || t.asked.kt_holding.load(SeqCst) > 0).await;
            }
            if step % 2 == 0 {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
        t.acked(sent).await;
        {
            let s = t.inner.lock().await;
            assert!(laptop.shown_to(&s).is_empty(), "nobody said whose it is");
            assert_eq!(s.history.waiting_for(&laptop.name).count(), 9);
        }
        t.asked.hold_kt_reads(None);
        until("shown", async || {
            laptop.shown_to(&*t.inner.lock().await) == laptop.now()
        })
        .await;
    }
    until("written", async || {
        t.inner.lock().await.all_changes().is_on_disk()
    })
    .await;
    let _ = t.stop.send(true);
    let seal = t.seal_key().await;
    let moments = std::mem::take(&mut *moments.lock().unwrap());
    let (mut in_a_look, mut again) = (0, 0);
    println!("{} moments", moments.len());
    assert!(moments.len() > 20);
    for (at, (dir, held)) in moments.into_iter().enumerate() {
        let mut s = t.started_with(&dir, &seal);
        in_a_look += usize::from(!s.history.names_waited_for().is_empty());
        let mut frames: VecDeque<String> = held.into();
        again += frames.len();
        while !frames.is_empty() {
            let taken = crate::receive::take(&mut s, &t.client, &mut frames).unwrap();
            assert!(!taken.undecryptable, "at {at}: a repeat taken for a loss");
        }
        let inner = Arc::new(Mutex::new(s));
        settle_names(&inner, &t.client).await;
        let s = inner.lock().await;
        assert!(s.history.names_waited_for().is_empty(), "at {at}");
        for (who, laptop) in laptops.iter().enumerate() {
            let shown = laptop.shown_to(&s);
            let done = given.iter().filter(|g| g.0 < at && g.1 == who).map(|g| g.2);
            let done = done.max().unwrap_or(0);
            assert!(
                laptop.thread[done..].contains(&shown),
                "at {at}: {} did {done} things: {shown:?}",
                laptop.name
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    println!("{in_a_look} of them with something waiting, {again} second copies");
    assert!(in_a_look > 10 && again > 0);
}

/// What waits costs no writes of its own: a backlog from a laptop nobody knows is written in
/// batches as any other, and once more when it is known whose it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_waits_is_written_with_the_rest() {
    let t = alice();
    let mut carol = t.knows("carol").await;
    t.has_to_ask_about("dave").await;
    t.asked.hold_kt_reads(Some("dave"));
    for n in 0..100 {
        t.asked.mail.put(&carol.says(&format!("m{n}")));
    }
    let dir = t.dir().await;
    let before = writes_in(&dir);
    t.listen();
    t.acked(100).await;
    until("asked", async || t.asked.kt_holding.load(SeqCst) > 0).await;
    t.asked.hold_kt_reads(None);
    until("shown", async || {
        carol.shown_to(&*t.inner.lock().await) == carol.now()
    })
    .await;
    let writes = writes_in(&dir) - before;
    println!("{writes} writes");
    assert!(writes <= 30, "{writes} writes for a hundred messages");
}

/// The relay cannot be asked, the vault locks and nothing of what waits stays in memory; days
/// later another process opens it, without a connection at first. It is there when somebody
/// can be asked.
#[tokio::test]
async fn what_waits_is_there_after_days_behind_a_locked_vault() {
    let _device = crate::test_device::take().await;
    let t = alice();
    let mut carol = t.knows("carol").await;
    t.asked.kt_silent.store(true, SeqCst);
    let seal = t.seal_key().await;
    {
        let mut s = t.inner.lock().await;
        let frame = |e| serde_json::json!({ "type": "message", "envelope": e }).to_string();
        let mut frames: VecDeque<String> = [
            frame(carol.says("one")),
            frame(carol.says("two")),
            frame(carol.changes("one", Some("one, edited"))),
        ]
        .into();
        let taken = crate::receive::take(&mut s, &t.client, &mut frames).unwrap();
        assert_eq!(taken.acks.len(), 3);
        assert!(taken.receipts.is_empty());
        assert_eq!(taken.after[0].attr_resolve.as_deref(), Some("carol"));
    }
    assert!(!resolve_attr_and_replay(&t.inner, &t.client, "carol").await);
    cmd::setup::do_lock(&t.inner).await;
    let dir = {
        let s = t.inner.lock().await;
        assert!(s.history.names_waited_for().is_empty(), "in memory, locked");
        s.data_dir.clone()
    };
    let inner = Arc::new(Mutex::new(t.started_with(&dir, &seal)));
    settle_names(&inner, &t.client).await;
    assert!(carol.shown_to(&*inner.lock().await).is_empty());
    assert_eq!(inner.lock().await.history.waiting_for("carol").count(), 3);
    t.asked.kt_silent.store(false, SeqCst);
    settle_names(&inner, &t.client).await;
    let s = inner.lock().await;
    assert_eq!(carol.shown_to(&s), carol.now());
    assert!(s.history.names_waited_for().is_empty());
}

/// A sticker that waited through a restart is a sticker, its picture is not deleted meanwhile,
/// and goes when it turns out to be nobody's.
#[tokio::test]
async fn a_sticker_waits_with_its_picture() {
    for theirs in [true, false] {
        let t = alice();
        let carol = t.knows("carol").await;
        let picture = crate::stickers::tests::picture(3);
        let laptop = carol.account.ratchet_ref().identity_key();
        let event = InboundEvent::Message {
            sender_identity_key: laptop,
            sender_username: "carol".into(),
            msg_id: "sticker".into(),
            body: client_core::sticker::FALLBACK.into(),
            sent_at: now_secs(),
            reply: None,
            expire_secs: None,
            forwarded: false,
            sticker: Some(picture.clone()),
        };
        let sticker = picture.reference();
        let seal = t.seal_key().await;
        let dir = t.dir().await;
        {
            let mut s = t.inner.lock().await;
            assert!(quarantine(&mut s, &event).is_some());
            s.persist().unwrap();
        }
        let s = t.started_with(&dir, &seal);
        s.persist().unwrap();
        assert!(s.sticker_picture(&sticker.hash).unwrap().read().is_some());
        if !theirs {
            let alone = roster(1, &[&carol.phone]);
            t.client.keep_resolve_for_tests("carol", alone);
        }
        let inner = Arc::new(Mutex::new(s));
        assert!(resolve_attr_and_replay(&inner, &t.client, "carol").await);
        let s = inner.lock().await;
        let shown = s.history.message(&carol.phone, "sticker");
        let shown = shown.and_then(|m| m.sticker.clone());
        assert_eq!(shown, theirs.then(|| sticker.clone()));
        let read = s.sticker_picture(&sticker.hash).unwrap().read();
        assert_eq!(read.is_some(), theirs);
    }
}

/// What nobody could be asked about is asked about again: in the first hour often, later once an
/// hour, and not while it is being asked about.
#[tokio::test]
async fn a_name_is_asked_about_again_and_more_rarely() {
    let t = alice();
    let mut s = t.inner.lock().await;
    let text = |name: &str| InboundEvent::Knock {
        sender_identity_key: format!("{name}'s laptop"),
        sender_username: name.into(),
    };
    s.history.wait_for("new", &text("new"), now_secs());
    s.history.wait_for("old", &text("old"), now_secs() - 7200);
    assert_eq!(names_due(&s, false), ["new"]);
    assert_eq!(names_due(&s, true), ["new", "old"]);
    s.attr_inflight.insert("new".into());
    assert_eq!(names_due(&s, true), ["old"]);
    // For a day: at once and twice soon after, then every five minutes, at everything hourly.
    let mut at = Duration::ZERO;
    let day = rounds().map(|(wait, all)| {
        at += wait;
        (at.as_secs(), all)
    });
    let day: Vec<_> = day.take_while(|(at, _)| *at <= 86400).collect();
    assert_eq!(day[..4], [(0, true), (15, true), (75, true), (375, false)]);
    assert_eq!(day.len(), 3 + 287);
    assert_eq!(day.iter().filter(|(_, all)| *all).count(), 3 + 23);
}

/// Something waited for longer than the relay keeps anything. As long as nobody can be asked it
/// waits on; a relay that answers and does not know the name ends it.
#[tokio::test]
async fn being_offline_gives_nothing_up() {
    let t = alice();
    let long_ago = now_secs() - 40 * 24 * 3600;
    {
        let mut s = t.inner.lock().await;
        s.history.pin_contact("carol", "phone", true);
        let knock = InboundEvent::Knock {
            sender_identity_key: "laptop".into(),
            sender_username: "carol".into(),
        };
        s.history.wait_for("carol", &knock, long_ago);
    }
    let waits = async || t.inner.lock().await.history.waiting_for("carol").count();
    t.asked.kt_silent.store(true, SeqCst);
    settle_names(&t.inner, &t.client).await;
    assert_eq!(waits().await, 1);
    t.asked.kt_silent.store(false, SeqCst);
    settle_names(&t.inner, &t.client).await; // 404
    assert_eq!(waits().await, 0);
}

/// A name nobody here knows any more, nor the relay: what waited for it is a stranger's.
#[tokio::test]
async fn what_waits_for_a_name_no_longer_known_is_a_strangers() {
    let t = alice();
    let from = |key: &str| InboundEvent::Message {
        sender_identity_key: key.into(),
        sender_username: "max".into(),
        msg_id: key.into(),
        body: "hello".into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: None,
    };
    {
        let mut s = t.inner.lock().await;
        s.history.apply(&from("one"));
        assert!(quarantine(&mut s, &from("other")).is_some());
    }
    settle_names(&t.inner, &t.client).await;
    {
        let mut s = t.inner.lock().await;
        assert_eq!(s.history.waiting_for("max").count(), 1, "still asked for");
        assert!(s.history.decline_request("one", false));
    }
    settle_names(&t.inner, &t.client).await;
    let s = t.inner.lock().await;
    assert!(s.history.names_waited_for().is_empty());
    assert!(s.history.request_pending_for_key("other"));
}
