//! A message is recorded when it is sent, and goes out once, by itself, whenever it can: with
//! the network gone, a relay that refuses, a post whose answer was lost, a lock, a restart;
//! and what the user takes back while it waits does not go.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::outcome::said;
use super::*;
use crate::call::group_test_mesh::{real_pair, Asked, Device, Pair};
use crate::call::test_relay::Net;

pub(super) fn ids(envelopes: &[serde_json::Value]) -> Vec<String> {
    envelopes
        .iter()
        .map(|e| e["msg_id"].as_str().unwrap().to_string())
        .collect()
}

/// Two contacts on a relay that has said it knows nothing of devices.
pub(super) async fn pair() -> Pair {
    let pair = real_pair();
    pair.owner.inner.lock().await.prefs.relay_multi_device = Some(false);
    pair
}

/// The ids of the envelopes the device's relay accepted, in arrival order.
fn accepted_ids(device: &Device) -> Vec<String> {
    ids(&device.take_posted())
}

pub(crate) async fn until(what: &str, mut is: impl AsyncFnMut() -> bool) {
    // (A dead socket is given up on after 20 s, and on a full machine it can take three.)
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    while !is().await {
        assert!(tokio::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Posts to mute for one that gets no answer at all: a connection that ends under it is replaced
/// once, with the same bytes (`client_core`'s `http`).
const UNHEARD: usize = 2;

pub(super) async fn until_asked(what: &str, asked: &Asked, is: impl Fn(&Asked) -> usize, n: usize) {
    until(what, async || is(asked) >= n).await;
}

pub(crate) async fn send(inner: &Arc<Mutex<Session>>, to: &str, text: &str) -> MsgView {
    cmd::chat::send_inner(inner, to.into(), text.into(), None)
        .await
        .expect("recorded")
}

/// Wait for `msg_id` to be out.
pub(crate) async fn out(inner: &Arc<Mutex<Session>>, msg_id: &str) {
    let outcome = outcome(inner, msg_id, Duration::from_secs(40)).await;
    assert_eq!(outcome, Outcome::Out);
}

pub(super) async fn key_of(inner: &Arc<Mutex<Session>>, name: &str) -> String {
    let s = inner.lock().await;
    s.history.pinned_contact_key(name).unwrap().to_string()
}

/// What a thread shows: each message's text and state, in order.
pub(super) async fn shown(inner: &Arc<Mutex<Session>>, peer: &str) -> Vec<(String, &'static str)> {
    let s = inner.lock().await;
    let mut rows: Vec<MsgView> = s
        .history
        .messages(peer)
        .iter()
        .filter(|m| m.direction == Direction::Outgoing && !m.system)
        .map(MsgView::from)
        .collect();
    for m in &mut rows {
        if let Some(waiting) = s.history.unsent_by_id(&m.msg_id) {
            m.not_out(waiting);
        }
    }
    rows.extend(s.history.unsealed(peer).map(MsgView::from));
    rows.into_iter().map(|m| (m.body, m.status)).collect()
}

pub(super) fn rows(of: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
    of.iter().map(|(b, s)| (b.to_string(), *s)).collect()
}

/// The process ends here (nothing it has only in memory is written) and starts again: the
/// account and history from the disk, on the same relay.
pub(super) async fn restarted(device: &Device) -> Arc<Mutex<Session>> {
    let was = device.inner.lock().await;
    let mut s = Session {
        data_dir: was.data_dir.clone(),
        client: Some(device.asked.client()),
        multi_device: was.multi_device,
        prefs: was.prefs.clone(),
        ..Session::default()
    };
    let seal = was.account.as_ref().unwrap().seal_key_bytes();
    let account = unlock_with_seal_key(&seal, &std::fs::read(s.vault_path()).unwrap()).unwrap();
    s.history = s.read_history(&account);
    s.account = Some(account);
    Arc::new(Mutex::new(s))
}

/// The history as a restart would find it.
pub(crate) async fn on_disk(inner: &Arc<Mutex<Session>>) -> History {
    let s = inner.lock().await;
    let sealed = std::fs::read(s.history_path()).unwrap();
    History::open(&s.account.as_ref().unwrap().data_key(), &sealed)
}

/// As the session's loop does at an unlock and when the network is back.
pub(crate) async fn came_back(inner: &Arc<Mutex<Session>>) {
    let client = inner.lock().await.client.clone().unwrap();
    let inner = inner.clone();
    tokio::spawn(async move { resume(&inner, &client).await });
}

/// The old process's session: what is left of its tasks finds nothing to do.
pub(crate) async fn ended(inner: &Arc<Mutex<Session>>) {
    let mut s = inner.lock().await;
    if let Some(client) = s.client.take() {
        client.retire();
    }
    s.account = None;
    s.history = History::new();
}

#[tokio::test]
async fn a_send_refused_for_rate_waits_and_goes_once_in_order() {
    let pair = pair().await;
    let owner = &pair.owner;
    // The first post is refused (the relay says: one second); the second message is made
    // inside that second, when the relay would take it.
    owner.asked.refuse_posts(1);
    let one = send(&owner.inner, pair.peer_name, "one").await;
    assert_eq!(one.status, "sending", "recorded, not out");
    until_asked(
        "refused",
        &owner.asked,
        |a| a.refused.load(Ordering::SeqCst),
        1,
    )
    .await;
    let two = send(&owner.inner, pair.peer_name, "two").await;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    assert_eq!(
        shown(&owner.inner, &peer).await[0],
        ("one".to_string(), "sending"),
        "a refusal for rate is not a failure"
    );
    out(&owner.inner, &two.msg_id).await;
    out(&owner.inner, &one.msg_id).await;
    assert_eq!(owner.asked.refused.load(Ordering::SeqCst), 1);
    // Each went once, and the later one did not overtake the one that waited.
    assert_eq!(accepted_ids(owner), [one.msg_id, two.msg_id]);
    assert_eq!(
        shown(&owner.inner, &peer).await,
        rows(&[("one", "sent"), ("two", "sent")])
    );
}

/// Written with no network: there at once, through a restart, and out by itself — in the
/// order written, once each — when the relay can be reached.
#[tokio::test]
async fn messages_written_offline_survive_a_restart_and_go_out_once_in_order() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.set_net(Net::Down);
    let mut wrote = Vec::new();
    for text in ["one", "two", "three"] {
        wrote.push(send(&owner.inner, pair.peer_name, text).await.msg_id);
    }
    let waiting = rows(&[("one", "sending"), ("two", "sending"), ("three", "sending")]);
    assert_eq!(shown(&owner.inner, &peer).await, waiting);
    let again = restarted(owner).await;
    ended(&owner.inner).await;
    assert_eq!(shown(&again, &peer).await, waiting, "after a restart");
    assert!(owner.take_posted().is_empty());
    owner.asked.set_net(Net::Up);
    came_back(&again).await;
    for id in &wrote {
        out(&again, id).await;
    }
    // (A last try of the process that ended may have been on its way: the same envelope, which
    // the relay knows for a repeat.)
    let mut posted = owner.take_posted();
    posted.dedup();
    assert_eq!(ids(&posted), wrote);
    assert_eq!(
        shown(&again, &peer).await,
        rows(&[("one", "sent"), ("two", "sent"), ("three", "sent")])
    );
}

/// The post landed and its answer was lost; the app was killed on top. What goes out again is
/// the very envelope the relay already has — which is how it knows it for a repeat — and not
/// a second message.
#[tokio::test]
async fn a_post_that_landed_unanswered_is_repeated_as_the_same_envelope() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.mute_posts(UNHEARD);
    let sent = send(&owner.inner, pair.peer_name, "once").await;
    until_asked(
        "landed",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        UNHEARD,
    )
    .await;
    // Killed before it was tried again.
    let again = restarted(owner).await;
    ended(&owner.inner).await;
    let mut first = owner.take_posted();
    first.dedup();
    let client = again.lock().await.client.clone().unwrap();
    drain_outbox(&again, &client).await;
    out(&again, &sent.msg_id).await;
    let second = owner.take_posted();
    assert_eq!(ids(&first), [sent.msg_id]);
    assert_eq!(first, second, "the same envelope, to the byte");
}

/// …and without the kill, by itself.
#[tokio::test]
async fn a_post_without_an_answer_is_made_again_by_itself() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.mute_posts(1);
    let sent = send(&owner.inner, pair.peer_name, "once").await;
    out(&owner.inner, &sent.msg_id).await;
    let posted = owner.take_posted();
    assert_eq!(posted.len(), 2);
    assert_eq!(posted[0], posted[1]);
}

/// Lock the session as `do_lock` does, as far as sending goes; hand back what unlocks it.
pub(super) async fn locked(inner: &Arc<Mutex<Session>>) -> Account {
    let mut s = inner.lock().await;
    crate::chat_outbox::hand_over_at_lock(inner, &mut s);
    s.history = History::new();
    s.account.take().unwrap()
}

pub(super) async fn unlock(inner: &Arc<Mutex<Session>>, account: Account) {
    let client = {
        let mut s = inner.lock().await;
        let sealed = std::fs::read(s.history_path()).unwrap();
        s.history = History::open(&account.data_key(), &sealed);
        s.account = Some(account);
        s.unlock_seq += 1;
        s.client.clone().unwrap()
    };
    resume(inner, &client).await;
}

/// The vault locks while a message is on its way to the relay. It is in our own thread after
/// the unlock, as sent — and not posted a second time.
#[tokio::test]
async fn a_lock_in_the_middle_of_a_post_neither_loses_nor_repeats_the_message() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.hold_posts();
    let one = send(&owner.inner, pair.peer_name, "one").await;
    until_asked(
        "on its way",
        &owner.asked,
        |a| a.holding.load(Ordering::SeqCst),
        1,
    )
    .await;
    let sealed = tokio::time::Instant::now();
    let two = send(&owner.inner, pair.peer_name, "two").await;
    // Sealed behind the first: due, and not begun.
    until("sealed", async || {
        owner.inner.lock().await.history.outbox_len() == 2
    })
    .await;
    let account = locked(&owner.inner).await;
    owner.asked.let_posts_in();
    until("the task let go", async || {
        !owner.client.mailbox_busy(&mailbox_of(pair.peer_name))
    })
    .await;
    // Both were sealed: they need no key to go, and went (unless this machine took so long
    // over it that the second was due another look at its recipient's devices).
    let went = owner.asked.arrived.load(Ordering::SeqCst);
    assert!(
        went == 2 || sealed.elapsed() >= Duration::from_secs(8),
        "{went}"
    );
    unlock(&owner.inner, account).await;
    out(&owner.inner, &two.msg_id).await;
    assert_eq!(
        shown(&owner.inner, &peer).await,
        rows(&[("one", "sent"), ("two", "sent")])
    );
    assert_eq!(accepted_ids(owner), [one.msg_id, two.msg_id]);
}

fn mailbox_of(name: &str) -> String {
    identity_hash_for(name)
}

/// Locked with the network gone: nothing is lost, and it goes at the unlock.
#[tokio::test]
async fn what_waits_at_a_lock_goes_at_the_unlock() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.set_net(Net::Down);
    let one = send(&owner.inner, pair.peer_name, "one").await;
    let account = locked(&owner.inner).await;
    owner.asked.set_net(Net::Up);
    tokio::time::sleep(Duration::from_millis(300)).await;
    unlock(&owner.inner, account).await;
    out(&owner.inner, &one.msg_id).await;
    assert_eq!(accepted_ids(owner), [one.msg_id]);
}

#[tokio::test]
async fn a_message_deleted_while_it_waits_is_not_posted() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    // Sealed, refused, waiting for the relay's window — and deleted.
    owner.asked.refuse_posts(1);
    let gone = send(&owner.inner, pair.peer_name, "gone").await;
    until_asked(
        "refused",
        &owner.asked,
        |a| a.refused.load(Ordering::SeqCst),
        1,
    )
    .await;
    owner
        .inner
        .lock()
        .await
        .history
        .delete_message(&peer, &gone.msg_id);
    let kept = send(&owner.inner, pair.peer_name, "kept").await;
    out(&owner.inner, &kept.msg_id).await;
    assert_eq!(accepted_ids(owner), [kept.msg_id]);
    assert_eq!(shown(&owner.inner, &peer).await, rows(&[("kept", "sent")]));
}

/// Deleting for everyone: one that is only typed is simply gone; one that is sealed, and may
/// have got there, is followed by its deletion.
#[tokio::test]
async fn deleting_a_waiting_message_for_everyone_tells_whoever_may_have_it() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let delete = async |id: &str| {
        cmd::chat::delete_everyone_inner(&owner.inner, pair.peer_name, &peer, id)
            .await
            .unwrap();
    };
    // It landed, and we do not know.
    owner.asked.mute_posts(UNHEARD);
    let there = send(&owner.inner, pair.peer_name, "there").await;
    until_asked(
        "landed",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        UNHEARD,
    )
    .await;
    delete(&there.msg_id).await;
    until_asked(
        "the deletion",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        UNHEARD + 1,
    )
    .await;
    assert!(shown(&owner.inner, &peer).await.is_empty());
    let mut posted = owner.take_posted();
    posted.dedup();
    let mut events = Vec::new();
    for e in &posted {
        events.push(
            pair.peer
                .open(&serde_json::from_value(e.clone()).unwrap())
                .await,
        );
    }
    assert!(
        matches!(&events[..], [
            Some(InboundEvent::Message { body, msg_id: sent, .. }),
            Some(InboundEvent::MessageDeleted { msg_id, .. }),
        ] if body == "there" && sent == msg_id),
        "{events:?}"
    );
}

/// An edit made while the message waits: before it is sealed, it goes out as it now reads;
/// after, the edit follows it.
#[tokio::test]
async fn an_edit_of_a_waiting_message_reaches_them_after_it() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.refuse_posts(1);
    let m = send(&owner.inner, pair.peer_name, "teh").await;
    until_asked(
        "refused",
        &owner.asked,
        |a| a.refused.load(Ordering::SeqCst),
        1,
    )
    .await;
    cmd::chat::edit_inner(&owner.inner, pair.peer_name, &peer, &m.msg_id, "the")
        .await
        .unwrap();
    until_asked(
        "both",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        2,
    )
    .await;
    let posted = owner.take_posted();
    let first = pair
        .peer
        .open(&serde_json::from_value(posted[0].clone()).unwrap())
        .await;
    let then = pair
        .peer
        .open(&serde_json::from_value(posted[1].clone()).unwrap())
        .await;
    assert!(matches!(first, Some(InboundEvent::Message { body, .. }) if body == "teh"));
    assert!(matches!(then, Some(InboundEvent::MessageEdited { body, .. }) if body == "the"));
    assert_eq!(shown(&owner.inner, &peer).await, rows(&[("the", "sent")]));
}

/// A receipt (or anything else sealed to the same device) made while a message waits goes
/// behind it.
#[tokio::test]
async fn a_receipt_does_not_overtake_a_message_that_waits() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    // Its post did not get through: it is tried again in a moment, and nobody holds the line.
    owner.asked.drop_posts(1);
    let m = send(&owner.inner, pair.peer_name, "first").await;
    until("given up for now", async || {
        owner.asked.posts_to_drop() == 0 && !owner.client.mailbox_busy(&mailbox_of(pair.peer_name))
    })
    .await;
    {
        let mut s = owner.inner.lock().await;
        s.history.record_full(
            &peer,
            Direction::Incoming,
            "theirs",
            "hi",
            now_secs(),
            None,
            None,
        );
    }
    cmd::receipts::mark_seen_first(&owner.inner, pair.peer_name.into(), peer)
        .await
        .unwrap();
    until_asked(
        "both",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        2,
    )
    .await;
    assert_eq!(accepted_ids(owner)[0], m.msg_id);
}

/// Typing stays home while anything for them waits, not only a message: a receipt that did not
/// get through.
#[tokio::test]
async fn typing_does_not_overtake_a_receipt_that_waits() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let receipt = sealed_copy(&pair, "receipt").await;
    {
        let mut s = owner.inner.lock().await;
        s.history.outbox_push(vec![receipt], 0);
    }
    cmd::chat::set_typing_inner(&owner.inner, pair.peer_name.into(), peer, true)
        .await
        .unwrap();
    assert!(owner.take_posted().is_empty());
}

/// "Mark read" shows at once, however long the relay takes to take the receipt.
#[tokio::test]
async fn marking_read_does_not_wait_for_the_relay() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.inner.lock().await.history.record_full(
        &peer,
        Direction::Incoming,
        "theirs",
        "hi",
        now_secs(),
        None,
        None,
    );
    owner.asked.set_net(Net::BlackHole);
    let read = cmd::receipts::mark_seen_first(&owner.inner, pair.peer_name.into(), peer.clone());
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("it waited for the relay")
        .unwrap();
    assert_eq!(owner.inner.lock().await.history.unread_count(&peer), 0);
}

#[tokio::test]
async fn an_envelope_the_relay_will_never_take_fails_the_message_and_says_why() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.reject_posts(1);
    let m = send(&owner.inner, pair.peer_name, "no").await;
    let outcome = outcome(&owner.inner, &m.msg_id, Duration::from_secs(40)).await;
    assert!(matches!(outcome, Outcome::Failed(why) if why.contains("400")));
    assert_eq!(shown(&owner.inner, &peer).await, rows(&[("no", "failed")]));
    // (Known here before it is written; the page is told after.)
    let failed = |h: &History| {
        h.unsent_by_id(&m.msg_id)
            .is_some_and(|m| m.failed.is_some())
    };
    until("written", async || failed(&on_disk(&owner.inner).await)).await;
    // It stands so after a restart; Retry sends that message, not a second one.
    let again = restarted(owner).await;
    ended(&owner.inner).await;
    assert_eq!(shown(&again, &peer).await, rows(&[("no", "failed")]));
    retry_send_inner(&again, &m.msg_id).await.unwrap();
    retry_send_inner(&again, &m.msg_id).await.unwrap(); // pressed twice
    out(&again, &m.msg_id).await;
    assert_eq!(accepted_ids(owner), [m.msg_id]);
}

/// Blocked while a message to them waits: it does not go, and says why.
#[tokio::test]
async fn a_message_to_a_contact_blocked_meanwhile_does_not_go() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.set_net(Net::Down);
    let m = send(&owner.inner, pair.peer_name, "wait").await;
    {
        let mut s = owner.inner.lock().await;
        s.history
            .with_contact_mut(pair.peer_name, |c| c.blocked = true);
        fail(&owner.inner, &mut s, &peer, false, "blocked");
    }
    owner.asked.set_net(Net::Up);
    came_back(&owner.inner).await;
    assert!(matches!(
        outcome(&owner.inner, &m.msg_id, Duration::from_secs(5)).await,
        Outcome::Failed(_)
    ));
    // Sending it again while they are blocked fails again.
    retry_send_inner(&owner.inner, &m.msg_id).await.unwrap();
    until("failed again", async || {
        let s = owner.inner.lock().await;
        s.history
            .unsent_by_id(&m.msg_id)
            .is_some_and(|m| m.failed.as_deref().is_some_and(|f| f.contains("unblock")))
    })
    .await;
    assert!(owner.take_posted().is_empty());
}

/// What the peer's device makes of what reached the relay.
async fn opened_by_peer(pair: &Pair, posted: &[serde_json::Value]) -> Vec<InboundEvent> {
    let mut events = Vec::new();
    for e in posted {
        let envelope = serde_json::from_value(e.clone()).unwrap();
        events.extend(pair.peer.open(&envelope).await);
    }
    events
}

async fn block(inner: &Arc<Mutex<Session>>, name: &str, peer: &str, blocked: bool) {
    let mut s = inner.lock().await;
    s.history.with_contact_mut(name, |c| c.blocked = blocked);
    if blocked {
        fail(inner, &mut s, peer, false, "blocked — unblock to send");
    }
}

/// Why a failed message is said to have failed, and whether it is in doubt.
async fn failure(inner: &Arc<Mutex<Session>>, msg_id: &str) -> Option<(String, bool)> {
    let s = inner.lock().await;
    let m = s.history.unsent_by_id(msg_id)?;
    Some((m.failed.clone()?, m.in_doubt()))
}

/// They are blocked while the post of a message to them is out: until its answer comes nobody
/// can say whether they have it, and nobody says it was not sent; then they have it, and it is
/// shown as what it is. While they are blocked nothing more goes to them, and deleting it for
/// everyone says so instead of doing half of it; after that it is deleted there.
#[tokio::test]
async fn a_message_that_fails_while_its_post_is_out_is_not_called_unsent() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    owner.asked.hold_posts();
    let m = send(&owner.inner, pair.peer_name, "oops").await;
    let held = |a: &Asked| a.holding.load(Ordering::SeqCst);
    until_asked("its post is out", &owner.asked, held, 1).await;
    block(&owner.inner, pair.peer_name, &peer, true).await;
    let (why, in_doubt) = failure(&owner.inner, &m.msg_id).await.expect("failed");
    assert!(in_doubt && why.contains("may have got it") && why.contains("unblock"));
    {
        // (What is said when it happens is what the message shows.)
        let s = owner.inner.lock().await;
        let ids = std::slice::from_ref(&m.msg_id);
        assert_eq!(said(&s.history, ids, "blocked"), (true, why.as_str()));
        assert_eq!(said(&s.history, &[], "blocked"), (false, "blocked"));
    }
    assert_eq!(
        shown(&owner.inner, &peer).await,
        rows(&[("oops", "failed")])
    );
    // It lands.
    owner.asked.let_posts_in();
    until("shown as sent", async || {
        shown(&owner.inner, &peer).await == rows(&[("oops", "sent")])
    })
    .await;
    let refused =
        cmd::chat::delete_everyone_inner(&owner.inner, pair.peer_name, &peer, &m.msg_id).await;
    assert!(refused.unwrap_err().contains("unblock"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(owner.asked.arrived.load(Ordering::SeqCst), 1);
    assert_eq!(shown(&owner.inner, &peer).await, rows(&[("oops", "sent")]));
    block(&owner.inner, pair.peer_name, &peer, false).await;
    cmd::chat::delete_everyone_inner(&owner.inner, pair.peer_name, &peer, &m.msg_id)
        .await
        .unwrap();
    until_asked(
        "the deletion",
        &owner.asked,
        |a| a.arrived.load(Ordering::SeqCst),
        2,
    )
    .await;
    let events = opened_by_peer(&pair, &owner.take_posted()).await;
    assert!(
        matches!(&events[..], [
            InboundEvent::Message { msg_id: sent, .. },
            InboundEvent::MessageDeleted { msg_id, .. },
        ] if *sent == m.msg_id && *msg_id == m.msg_id),
        "{events:?}"
    );
}

/// The same with a post that landed and was never answered. Edited while they are blocked, the
/// edit goes to them behind the message sent again after that, which the relay takes for the one
/// it has. Deleted while they are blocked, it is gone here, and the user hears that they were not
/// told.
#[tokio::test]
async fn a_failed_message_they_may_have_is_edited_and_deleted_there_too() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer = key_of(&owner.inner, pair.peer_name).await;
    let landed = |a: &Asked| a.arrived.load(Ordering::SeqCst);
    owner.asked.mute_posts(UNHEARD);
    let m = send(&owner.inner, pair.peer_name, "tpyo").await;
    until_asked("landed", &owner.asked, landed, UNHEARD).await;
    block(&owner.inner, pair.peer_name, &peer, true).await;
    assert!(failure(&owner.inner, &m.msg_id).await.expect("failed").1);
    cmd::chat::edit_inner(&owner.inner, pair.peer_name, &peer, &m.msg_id, "typo")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(landed(&owner.asked), UNHEARD, "nothing goes to them now");
    assert_eq!(
        shown(&owner.inner, &peer).await,
        rows(&[("typo", "failed")])
    );
    // It is as much in doubt after a restart.
    let again = restarted(owner).await;
    ended(&owner.inner).await;
    assert!(failure(&again, &m.msg_id).await.expect("failed").1);
    block(&again, pair.peer_name, &peer, false).await;
    retry_send_inner(&again, &m.msg_id).await.unwrap();
    out(&again, &m.msg_id).await;
    until_asked("the edit behind it", &owner.asked, landed, UNHEARD + 2).await;
    assert_eq!(shown(&again, &peer).await, rows(&[("typo", "sent")]));
    let mut posted = owner.take_posted();
    posted.dedup();
    assert_eq!(ids(&posted)[0], m.msg_id);
    assert_eq!(ids(&posted)[1], m.msg_id, "the same message again");
    let events = opened_by_peer(&pair, &posted).await;
    assert!(
        matches!(&events[..], [
            InboundEvent::Message { body: first, .. },
            InboundEvent::Message { body: again, .. },
            InboundEvent::MessageEdited { msg_id, body: edited, .. },
        ] if first == "tpyo" && edited == "typo" && again == "typo" && *msg_id == m.msg_id),
        "{events:?}"
    );
    // Another one, deleted while it stands as failed.
    owner.asked.mute_posts(UNHEARD);
    let had = landed(&owner.asked);
    let m = send(&again, pair.peer_name, "no").await;
    until_asked("landed", &owner.asked, landed, had + UNHEARD).await;
    block(&again, pair.peer_name, &peer, true).await;
    let deleted = cmd::chat::delete_everyone_inner(&again, pair.peer_name, &peer, &m.msg_id).await;
    let why = deleted.unwrap_err();
    assert!(
        why.contains("Removed here") && why.contains("not told"),
        "{why}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(landed(&owner.asked), had + UNHEARD);
    assert_eq!(shown(&again, &peer).await, rows(&[("typo", "sent")]));
}

/// Nothing can be recorded: the send says so, and nothing goes out that a restart would not
/// know about.
#[tokio::test]
async fn a_send_that_cannot_be_recorded_fails_at_once() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.inner.lock().await.data_dir = "/nonexistent/sona-test".into();
    let sent = cmd::chat::send_inner(&owner.inner, pair.peer_name.into(), "x".into(), None).await;
    assert!(sent.is_err());
    assert!(owner.inner.lock().await.history.unsent().is_empty());
    assert!(owner.take_posted().is_empty());
}

#[tokio::test]
async fn typing_stays_home_while_the_relay_is_refusing() {
    let pair = pair().await;
    let owner = &pair.owner;
    let peer_key = key_of(&owner.inner, pair.peer_name).await;
    let typing = || {
        cmd::chat::set_typing_inner(
            &owner.inner,
            pair.peer_name.to_string(),
            peer_key.clone(),
            true,
        )
    };
    typing().await.unwrap();
    assert_eq!(owner.take_posted().len(), 1, "typing goes out normally");

    // A message the relay refuses for rate (the relay says: one second).
    owner.asked.refuse_posts(1);
    let sent = send(&owner.inner, pair.peer_name, "hi").await;
    // Before the relay has said anything, too: typing would get there ahead of it.
    typing().await.unwrap();
    // Once the relay has refused it (however slow this machine is to get there)…
    until_asked(
        "refused",
        &owner.asked,
        |a| a.refused.load(Ordering::SeqCst),
        1,
    )
    .await;
    typing().await.unwrap();
    out(&owner.inner, &sent.msg_id).await;
    let posted = owner.take_posted();
    assert_eq!(posted.len(), 1, "only the message went: {posted:?}");

    // Once the relay admits us again (a second after it refused, by its word), typing goes again.
    until("typing goes again", async || {
        typing().await.unwrap();
        !owner.take_posted().is_empty()
    })
    .await;
}

/// A real sealed envelope to the peer, to stand for a queued copy (only its id matters).
async fn sealed_copy(pair: &Pair, id: &str) -> client_core::Envelope {
    let owner = &pair.owner;
    let peer_key = key_of(&owner.inner, pair.peer_name).await;
    let mut s = owner.inner.lock().await;
    let contact = contact_for(pair.peer_name, &peer_key);
    let sess = &mut *s;
    let mut env = owner
        .client
        .prepare_typing_fanout(
            sess.account.as_mut().unwrap(),
            &sess.history,
            &contact,
            true,
        )
        .unwrap()
        .remove(0);
    env.msg_id = id.into();
    env
}

/// The durable outbox's posts wait out a refusal in their device's line, as every patient
/// post does: a self-sync copy refused for rate is not overtaken by what is sent to the same
/// device after it (it used to stop at the refusal and try again on the next pass, behind
/// everything sent meanwhile — after enough of that, its device can no longer open it).
#[tokio::test]
async fn the_outbox_waits_out_a_refusal_in_its_line() {
    let pair = pair().await;
    let owner = &pair.owner;
    let queued = sealed_copy(&pair, "queued").await;
    let later = sealed_copy(&pair, "later").await;
    owner
        .inner
        .lock()
        .await
        .history
        .outbox_push(vec![queued], now_secs());
    owner.asked.refuse_posts(1);
    let drain = {
        let (inner, client) = (owner.inner.clone(), owner.client.clone());
        tokio::spawn(async move { drain_outbox(&inner, &client).await })
    };
    until_asked(
        "the drain's post",
        &owner.asked,
        |a| a.refused.load(Ordering::SeqCst),
        1,
    )
    .await;
    // Sent to the same device after the queued copy: it goes behind it.
    owner.client.post_envelope_patient(&later).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), drain)
        .await
        .expect("the drain came back")
        .unwrap();
    assert_eq!(accepted_ids(owner), vec!["queued", "later"]);
    let left = owner.inner.lock().await.history.outbox_due(now_secs() + 60);
    assert!(left.is_empty(), "the posted copy left the outbox");
}

/// More than fits is sealed a window at a time, and all of it goes, in order.
#[tokio::test]
async fn a_long_backlog_goes_out_in_order() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.set_net(Net::Down);
    let mut wrote = Vec::new();
    for i in 0..SEALED_AT_ONCE * 2 + 3 {
        wrote.push(
            send(&owner.inner, pair.peer_name, &format!("m{i}"))
                .await
                .msg_id,
        );
    }
    owner.asked.set_net(Net::Up);
    came_back(&owner.inner).await;
    out(&owner.inner, wrote.last().unwrap()).await;
    assert_eq!(accepted_ids(owner), wrote);
}
