//! The chats on their way between two devices of an account (`cmd::handover`), both ends against
//! a stand-in relay that keeps sealed pieces: refused, held up, and cut off half way.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::history::handover::HandingState;
use client_core::Direction;

use super::handover::kick;
use super::own_order_tests::{linked, Linked};
use crate::*;

/// The pieces a stand-in relay keeps, and how it treats who brings them.
#[derive(Clone, Default)]
pub(crate) struct Pieces {
    kept: Arc<StdMutex<HashMap<String, Vec<u8>>>>,
    /// So many are taken before the rest are refused, with this status (0: none are).
    take: Arc<AtomicUsize>,
    refuse: Arc<AtomicU16>,
    pub(crate) refused: Arc<AtomicUsize>,
    /// While set, whoever brings one waits.
    hold: Arc<AtomicBool>,
    holding: Arc<AtomicUsize>,
    /// Larger ones are refused as too large (0: none are).
    most: Arc<AtomicUsize>,
}

impl Pieces {
    fn refuse_after(&self, taken: usize, status: u16) {
        self.take.store(taken, SeqCst);
        self.refuse.store(status, SeqCst);
    }

    fn count(&self) -> usize {
        self.kept.lock().unwrap().len()
    }

    pub(crate) fn answer(&self, method: &str, id: &str, body: &[u8]) -> Vec<u8> {
        let say = |status: u16, body: &[u8]| {
            let head = format!(
                "HTTP/1.1 {status} So\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            [head.as_bytes(), body].concat()
        };
        if method == "GET" {
            return match self.kept.lock().unwrap().get(id) {
                Some(piece) => say(200, piece),
                None => say(404, b""),
            };
        }
        self.holding.fetch_add(1, SeqCst);
        while self.hold.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.holding.fetch_sub(1, SeqCst);
        let most = self.most.load(SeqCst);
        if most > 0 && body.len() > most {
            self.refused.fetch_add(1, SeqCst);
            return say(413, b"");
        }
        let refuse = self.refuse.load(SeqCst);
        let taken = self.take.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1));
        if refuse != 0 && taken.is_err() {
            self.refused.fetch_add(1, SeqCst);
            return say(refuse, b"");
        }
        let mut kept = self.kept.lock().unwrap();
        if kept.contains_key(id) {
            return say(409, b"");
        }
        kept.insert(id.to_string(), body.to_vec());
        say(200, b"")
    }
}

const PASSWORD: &str = "Alice-Password-123!";

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..2400 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never: {what}");
}

/// Alice's primary, which knows its devices as an unlock leaves it.
async fn primary() -> Linked {
    let t = linked();
    let mut s = t.inner.lock().await;
    s.history.set_self_primary_key(&t.alice_key);
    drop(s);
    t
}

/// Alice's linked device as a session of its own, which knows its primary and nothing else.
async fn other_device(t: &Linked) -> Arc<Mutex<Session>> {
    let mut account = std::mem::replace(
        &mut *t.linked.lock().await,
        crate::call::group_test_mesh::account("alice"),
    );
    let mut primary = t.inner.lock().await;
    let bundle = primary.account.as_mut().unwrap().ratchet().create_bundle();
    account.ratchet().establish_outbound(&bundle).unwrap();
    let mut s = Session::default();
    s.history.set_self_device(&t.devices[1].device_id, false);
    s.history.set_self_primary_key(&t.alice_key);
    s.client = Some(primary.client.clone().unwrap());
    s.data_dir = primary.data_dir.join("other");
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.account = Some(account);
    Arc::new(Mutex::new(s))
}

/// `n` messages of about `size` bytes with Bob on the primary.
async fn chat(t: &Linked, n: usize, size: usize) {
    let mut s = t.inner.lock().await;
    let text = "x".repeat(size);
    for i in 0..n {
        let at = now_secs() - 100_000 + i as u64;
        s.history
            .record(&t.bob_key, Direction::Incoming, &format!("m{i}"), &text, at);
    }
}

/// The other device asks for its chats, and they are granted on the primary with the password.
async fn asked(t: &Linked, other: &Arc<Mutex<Session>>) {
    let (id, key) = {
        let mut s = other.lock().await;
        let sess = &mut *s;
        let client = sess.client.clone().unwrap();
        let account = sess.account.as_mut().unwrap();
        let env = client.asking(account, &mut sess.history, None, None, None);
        env.unwrap();
        s.persist().unwrap();
        let asked = s.history.taking().unwrap().asked().unwrap().clone();
        (asked.provisioning_id, asked.link_secret_b64)
    };
    let mut s = t.inner.lock().await;
    let device = &t.devices[1].identity_key;
    let answered = s.history.answer_handover(device, &id, &key, PASSWORD);
    answered.unwrap();
    s.persist().unwrap();
    kick(&t.inner, &mut s);
}

async fn state(t: &Linked) -> Option<HandingState> {
    let s = t.inner.lock().await;
    s.history.handing_to(&t.devices[1].identity_key)
}

/// The other device opens what is there with the password, and looks for the rest.
async fn opened(t: &Linked, other: &Arc<Mutex<Session>>) {
    let client = t.client.clone();
    until("what opens the chats is there", async || {
        let mut s = other.lock().await;
        client.open_asked(&mut s.history, PASSWORD).await.is_ok()
    })
    .await;
    let mut s = other.lock().await;
    s.persist().unwrap();
    kick(other, &mut s);
}

async fn has(other: &Arc<Mutex<Session>>, t: &Linked, n: usize) -> bool {
    other.lock().await.history.messages(&t.bob_key).len() == n
}

#[tokio::test]
async fn the_chats_get_across_a_relay_that_refuses_for_a_while_and_nobody_waits_for_them() {
    let t = primary().await;
    chat(&t, 1500, 4000).await; // 6 MB: three parts
    let other = other_device(&t).await;
    t.asked.pieces.hold.store(true, SeqCst);
    asked(&t, &other).await;
    let pieces = t.asked.pieces.clone();
    until("the first part under way", async || {
        pieces.holding.load(SeqCst) == 1
    })
    .await;
    // The session is free while it is.
    for _ in 0..20 {
        let free = tokio::time::timeout(Duration::from_millis(200), t.inner.lock()).await;
        drop(free.expect("held while a part goes up"));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state(&t).await, Some(HandingState::Sending));
    pieces.refuse_after(1, 429);
    pieces.hold.store(false, SeqCst);
    until("refused", async || pieces.refused.load(SeqCst) >= 2).await;
    pieces.refuse_after(0, 0);
    opened(&t, &other).await;
    until("all of them there", async || has(&other, &t, 1500).await).await;
    until("all of them out", async || state(&t).await.is_none()).await;
    assert!(!other.lock().await.history.taking().unwrap().whole_waits());
    until("what the other device has on its disk", async || {
        let s = other.lock().await;
        let kept = s.read_history(s.account.as_ref().unwrap());
        kept.messages(&t.bob_key).len() == 1500
    })
    .await;
}

#[tokio::test]
async fn a_primary_closed_half_way_goes_on_at_the_next_unlock() {
    let t = primary().await;
    chat(&t, 1500, 4000).await;
    let other = other_device(&t).await;
    // The first part and what opens it, and then nothing gets through any more.
    t.asked.pieces.refuse_after(2, 503);
    asked(&t, &other).await;
    let pieces = t.asked.pieces.clone();
    until("stuck", async || pieces.refused.load(SeqCst) >= 1).await;
    opened(&t, &other).await;
    until("the first of them there", async || {
        !has(&other, &t, 0).await
    })
    .await;
    assert!(!has(&other, &t, 1500).await);
    {
        let mut s = t.inner.lock().await;
        let account = s.account.take().unwrap();
        s.history = s.read_history(&account);
        s.unlock_seq += 1;
        s.account = Some(account);
        assert!(s.history.handover_due().is_some());
        pieces.refuse_after(0, 0);
        kick(&t.inner, &mut s);
    }
    until("all of them there", async || has(&other, &t, 1500).await).await;
}

#[tokio::test]
async fn stickers_come_along_those_of_the_chats_and_the_users_own() {
    let t = primary().await;
    let picture = crate::stickers::tests::picture;
    let (theirs, first, second) = (picture(1), picture(2), picture(3));
    {
        let mut s = t.inner.lock().await;
        for sticker in [&theirs, &second, &first] {
            s.keep_sticker(&sticker.webp).unwrap();
        }
        s.add_my_sticker(second.reference()).unwrap();
        s.add_my_sticker(first.reference()).unwrap();
        let event = InboundEvent::Message {
            sender_identity_key: t.bob_key.clone(),
            sender_username: "bob".into(),
            msg_id: "m".into(),
            body: "a sticker".into(),
            sent_at: now_secs(),
            reply: None,
            forwarded: false,
            expire_secs: None,
            sticker: Some(theirs.clone()),
        };
        s.history.apply(&event);
        assert_eq!(s.history.sticker_pictures().len(), 1);
    }
    let other = other_device(&t).await;
    asked(&t, &other).await;
    opened(&t, &other).await;
    until("the pictures there", async || {
        let s = other.lock().await;
        s.my_stickers().unwrap_or_default().len() == 2
    })
    .await;
    let s = other.lock().await;
    assert_eq!(
        s.my_stickers().unwrap(),
        [first.reference(), second.reference()]
    );
    for sticker in [&theirs, &first, &second] {
        let here = s.sticker_picture(&sticker.reference().hash).unwrap();
        assert_eq!(here.read().unwrap(), sticker.webp);
    }
}

#[tokio::test]
async fn a_relay_that_takes_only_small_pieces_gets_small_ones() {
    let t = primary().await;
    chat(&t, 900, 4000).await; // 3.6 MB
    let other = other_device(&t).await;
    t.asked.pieces.most.store(2 * 1024 * 1024, SeqCst);
    asked(&t, &other).await;
    opened(&t, &other).await;
    until("all of them there", async || has(&other, &t, 900).await).await;
    assert!(t.asked.pieces.refused.load(SeqCst) >= 1);
    assert!(t.asked.pieces.count() > 4);
}

/// Receipts and typing were turned off before there was another device, which nobody was told: the
/// new device does as the person wants from the first chat it has.
#[tokio::test]
async fn what_the_person_turned_off_is_off_on_the_new_device() {
    let t = primary().await;
    {
        let mut s = t.inner.lock().await;
        (s.prefs.send_receipts, s.prefs.send_typing) = (false, false);
        assert!(cmd::own::from_before(&mut s));
        assert!(!cmd::own::from_before(&mut s), "once");
    }
    chat(&t, 3, 10).await;
    let other = other_device(&t).await;
    assert!(other.lock().await.prefs.send_receipts);
    asked(&t, &other).await;
    opened(&t, &other).await;
    until("the chats are there", async || has(&other, &t, 3).await).await;
    let s = other.lock().await;
    assert_eq!((s.prefs.send_receipts, s.prefs.send_typing), (false, false));
}

/// `history` with `value` for its `field`, as it is written to the disk.
fn with(history: &mut client_core::history::History, field: &str, value: serde_json::Value) {
    let mut all = serde_json::to_value(&*history).unwrap();
    all[field] = value;
    *history = serde_json::from_value(all).unwrap();
}

/// The primary was away for so long that nothing of it was kept. As soon as its linked device
/// answers, it asks that one by itself, and gets it.
#[tokio::test]
async fn a_primary_that_was_away_too_long_asks_the_linked_device_that_answers() {
    let t = primary().await;
    let other = other_device(&t).await;
    let device = t.devices[1].identity_key.clone();
    {
        let mut s = other.lock().await;
        let pinned = s
            .history
            .pin_roster("alice", 0, 1, &t.alice_key, t.devices.clone());
        pinned.unwrap();
        let (bob, now) = (&t.bob_key, now_secs() - 60);
        s.history.pin_contact("bob", bob, false);
        s.history
            .record(bob, Direction::Incoming, "missed", "missed", now);
        // What it got with the password when it was linked, and the primary has it too.
        let key = crypto_core::sync::link_secret_b64(&[9; 32]);
        let taken = serde_json::json!({
            "key": key, "run": 1, "next": 0, "whole": false, "news": false, "moved": now,
        });
        with(&mut s.history, "taking", taken);
        let given = serde_json::json!([{ "device": device, "key": key, "run": 1 }]);
        with(&mut t.inner.lock().await.history, "handing", given);
    }
    let mailbox = t
        .client
        .device_mailbox("alice", &t.devices[1].device_id)
        .unwrap();
    {
        let mut s = t.inner.lock().await;
        let mut there = other.lock().await;
        let bundle = there.account.as_mut().unwrap().ratchet().create_bundle();
        drop(there);
        let account = s.account.as_mut().unwrap();
        account.ratchet().establish_outbound(&bundle).unwrap();
        crate::cmd::handover::ask_since(&t.inner, &mut s, now_secs() - 3_600);
        s.history.apply(&InboundEvent::SelfNews {
            sender_identity_key: device.clone(),
            news: client_core::history::OwnNews {
                answer: true,
                ..Default::default()
            },
        });
        crate::cmd::own::follow(&t.inner, &mut s, true);
    }
    let mut request = None;
    until("the linked device is asked", async || {
        let posted = t.asked.posted.lock().unwrap();
        let its = posted.iter().find(|e| e["to"] == mailbox.as_str());
        request = its.cloned();
        request.is_some()
    })
    .await;
    {
        let mut s = other.lock().await;
        let frame = serde_json::json!({ "type": "message", "envelope": request });
        let account = s.account.as_mut().unwrap();
        let client_core::Decoded::Event { event, .. } =
            client_core::decode_frame(&frame.to_string(), account)
        else {
            panic!("it does not open");
        };
        let InboundEvent::HandoverAsked {
            sender_identity_key: from,
            link_secret_b64: key,
            shown,
            since,
            ..
        } = &event
        else {
            panic!("{event:?}");
        };
        assert!(s.history.grant_handover(from, key, shown, *since));
        s.persist().unwrap();
        kick(&other, &mut s);
    }
    until("it is there", async || {
        let s = t.inner.lock().await;
        s.history.message(&t.bob_key, "missed").is_some() && !s.history.takes()
    })
    .await;
}
