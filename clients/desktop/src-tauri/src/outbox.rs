//! The call-control outbox: claims, winners, terminals — short-lived and urgent, queued
//! durably before their first post and dropped only once the relay has them.
//!
//! Each control due is **pursued** by one task until the relay answers it or it expires. An
//! attempt is bounded ([`POST_TIMEOUT`]): the HTTP client has no timeout of its own, and a
//! post on a path that died — a hand-over, a network that drops everything — never returns.
//! While an attempt has no answer, a fresh one goes out every [`AGAIN_AFTER`], alongside it
//! (that one may be on a connection that will never answer, and the network may be back),
//! and at once when there is a sign the network is back (`Engine::network_back`).
//!
//! This is what a hang-up made while the network was gone depends on. It used to be posted
//! once, on a connection opened into the outage that never answered and was never given up:
//! the outbox waited on it for good, the terminal expired in the queue, and the other end —
//! resuming the call — showed "reconnecting…" until its window closed, minutes after this
//! end was reachable again.
//!
//! **Round the queue, not past what it holds.** What is sealed for a device normally goes behind
//! what waits for it (`chat_outbox`). A call cannot wait behind eighty messages, so its signals
//! go round them — as far as the device can still open every one of those afterwards
//! ([`may_pass`]).
//!
//! Only the relay **answering** counts toward a control's attempts: a refusal backs off and
//! gives up as before (`History::call_outbox_settle`); not getting through does not use up
//! anything — it is bounded by the control's own expiry. Nor does "later" (`429`): the relay
//! counts what we ask by the minute and says when it takes something again, and the control goes
//! then, if it is still worth anything ([`put_off`]; what the user sees of it is `relay_busy`'s).
//!
//! **Nothing is posted that a restart would not know of.** A signal is sealed with keys that must
//! not be used twice, so the state they were taken from is on the disk first (`saving`): checked
//! here, where everything a call seals goes out ([`post_offers`], [`pursue`]), whatever became
//! of the write where it was sealed. A control waits for a disk that refuses until it expires;
//! an offer is given up, and whoever posts it says why.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use crate::*;

/// One attempt may take this long (see the module docs). As long as a resume offer's.
const POST_TIMEOUT: Duration = Duration::from_secs(8);
/// A control with no answer yet is posted again this soon (see the module docs).
const AGAIN_AFTER: Duration = Duration::from_secs(3);
/// At most this many attempts at one control out at once.
const MAX_OUT: usize = 3;

/// A control sealed while the disk refused to be written waits this long before the next try.
const DISK_AGAIN: Duration = Duration::from_secs(1);

/// How long a call's signal waits for the next of the queued envelopes that are to go first, and
/// for them all (see [`may_pass`]).
const GIVE_WAY: Duration = Duration::from_secs(5);
const GIVE_WAY_IN_ALL: Duration = Duration::from_secs(20);

/// Wait until `envelope`, a call's, may go round what is queued for its device.
///
/// A receiving ratchet keeps the keys of a bounded number of messages it was passed over for: a
/// signal sealed after more than that, and there first, would make the oldest of them unopenable
/// for good. Up to there it goes at once, which is nearly always. Beyond, what has to be in
/// before it goes now — copies that were only sitting out their jitter included — and the signal
/// right behind that, not behind the whole queue. Nor is anything held back for its size while a
/// signal waits for it (`large_posts`). Not for ever: a queue that does not move, or takes most
/// of a ring's time, does not keep a phone from ringing.
pub(crate) async fn may_pass(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    envelope: &client_core::Envelope,
) {
    let mailbox = envelope.to.as_str();
    let since = tokio::time::Instant::now();
    let (mut left, mut moved) = (usize::MAX, since);
    let mut wanted = None;
    loop {
        {
            let mut s = inner.lock().await;
            let waiting = chat_outbox::waiting_for(&s, client, mailbox);
            if !client_core::sealorder::strands(envelope, &waiting) {
                return;
            }
            if waiting.len() < left {
                (left, moved) = (waiting.len(), tokio::time::Instant::now());
            }
            if moved.elapsed() >= GIVE_WAY || since.elapsed() >= GIVE_WAY_IN_ALL {
                crate::diag!(
                    "[call] a signal goes round {left} envelopes after {} ms: the oldest may not \
                     open there any more",
                    since.elapsed().as_millis()
                );
                return;
            }
            if s.account.is_some() {
                s.history.outbox_hurry(Some(mailbox), now_secs());
            }
        }
        if wanted.is_none() {
            wanted = Some(crate::large_posts::Wanted::new(client, mailbox));
            spawn_outbox_drain(inner.clone(), client.clone(), 0);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Post a call's offers, all at once, each as soon as it [`may_pass`]. None, if what they were
/// sealed from is not on the disk.
pub(crate) async fn post_offers(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    offers: &[client_core::Envelope],
) -> Vec<client_core::Result<()>> {
    if let Err(error) = sealed_on_disk(inner).await {
        crate::diag!("[call] offers NOT POSTED, the vault could not be written: {error}");
        let not_saved = || Err(client_core::ClientError::Protocol(NOT_SAVED.into()));
        return offers.iter().map(|_| not_saved()).collect();
    }
    let ready = |envelope| async move { may_pass(inner, client, &envelope).await };
    client.post_envelopes_when(offers, ready).await
}

/// What the user is told when a call's signal cannot be posted because of the disk.
pub(crate) const NOT_SAVED: &str = "Sona could not save to disk: the call did not go through";

/// Everything sealed so far is on the disk: written now, if it is not.
async fn sealed_on_disk(inner: &Arc<Mutex<Session>>) -> Result<(), String> {
    let sealed = {
        let s = inner.lock().await;
        let sealed = s.what_was_sealed();
        if !sealed.is_on_disk() {
            s.no_pause(); // a call waits for nothing it need not
        }
        sealed
    };
    sealed.on_disk(inner).await
}

/// The controls the relay has put off, and until when.
fn put_offs() -> &'static StdMutex<HashMap<ControlKey, tokio::time::Instant>> {
    static PUT_OFF: std::sync::OnceLock<StdMutex<HashMap<ControlKey, tokio::time::Instant>>> =
        std::sync::OnceLock::new();
    PUT_OFF.get_or_init(Default::default)
}

/// Until when the relay has put off one of `controls` (refused it for rate), the latest of them.
pub(crate) fn put_off(controls: &HashSet<ControlKey>) -> Option<tokio::time::Instant> {
    let put_offs = put_offs().lock().unwrap();
    let until = controls
        .iter()
        .filter_map(|c| put_offs.get(c))
        .max()
        .copied();
    until.filter(|until| *until > tokio::time::Instant::now())
}

/// A control as [`control_key`] names it: its msg id and recipient mailbox.
pub(crate) type ControlKey = (String, String);

/// The controls being pursued right now (msg id, recipient mailbox): a drain that finds one
/// leaves it to its pursuit.
fn pursued() -> &'static StdMutex<HashSet<ControlKey>> {
    static PURSUED: std::sync::OnceLock<StdMutex<HashSet<ControlKey>>> = std::sync::OnceLock::new();
    PURSUED.get_or_init(Default::default)
}

/// Controls handed over at a lock ([`hand_over_at_lock`]): no longer the vault's, posted to the
/// end by their pursuit without asking the history whether they are still due.
fn handed_over() -> &'static StdMutex<HashSet<ControlKey>> {
    static HANDED: std::sync::OnceLock<StdMutex<HashSet<ControlKey>>> = std::sync::OnceLock::new();
    HANDED.get_or_init(Default::default)
}

/// A queued control, by its msg id and recipient mailbox.
pub(crate) fn control_key(envelope: &client_core::Envelope) -> ControlKey {
    (envelope.msg_id.clone(), envelope.to.as_str().to_string())
}

/// Does one of `controls` still wait for the relay to take it?
pub(crate) fn still_queued(s: &Session, controls: &HashSet<ControlKey>) -> bool {
    controls
        .iter()
        .any(|(msg_id, mailbox)| s.history.call_outbox_holds(msg_id, mailbox))
}

/// Wait until the relay has taken all of `controls`, `at_most` this long.
pub(crate) async fn until_taken(
    inner: &Arc<Mutex<Session>>,
    controls: &HashSet<ControlKey>,
    at_most: Duration,
) {
    let give_up = tokio::time::Instant::now() + at_most;
    while still_queued(&*inner.lock().await, controls) && tokio::time::Instant::now() < give_up {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What `send` queues for the relay, by [`control_key`]. (`s` is held: nothing else does
/// meanwhile, and nothing is taken away.)
pub(crate) fn sends<R>(
    s: &mut Session,
    send: impl FnOnce(&mut Session) -> R,
) -> (R, HashSet<ControlKey>) {
    let before = queued_controls(s);
    let out = send(s);
    let sent = queued_controls(s).difference(&before).cloned().collect();
    (out, sent)
}

/// The controls queued and not yet taken by the relay, by [`control_key`]. Read under the
/// same lock as a send, the difference is exactly what that send queued: no drain can run
/// in between.
pub(crate) fn queued_controls(s: &Session) -> HashSet<ControlKey> {
    s.history
        .call_outbox_due(now_secs())
        .iter()
        .map(control_key)
        .collect()
}

fn schedule_call_outbox_retry(client: Arc<Client>, due_at: u64) {
    let inner = eng().session.clone();
    eng().spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(
                due_at.saturating_sub(now_secs()),
            )) => {}
            () = eng().network_back() => {}
        }
        drain_call_outbox(&inner, &client).await;
    });
}

/// Queue call controls before their first network attempt, then remove only relay-
/// accepted copies. Failures remain encrypted in the short-lived bounded outbox and are
/// retried on their backoff deadline.
pub(crate) fn post_call_controls(
    client: &Arc<Client>,
    s: &mut Session,
    envelopes: &[client_core::Envelope],
) -> Vec<Result<(), String>> {
    if envelopes.is_empty() {
        return Vec::new();
    }
    let now = now_secs();
    let queued = s.history.call_outbox_push(envelopes, now);
    let saved = s.persist();
    // The first attempt uses the same unlocked drain as every retry. Callers commonly
    // hold `Session` while constructing control state; scheduling instead of posting
    // here guarantees HTTP never extends that critical section.
    // (Also if the disk refused: they go as soon as it takes them, see the module docs.)
    schedule_call_outbox_retry(client.clone(), now);
    if let Err(error) = saved {
        crate::diag!("[call] a control waits, the vault could not be written: {error}");
        return (0..envelopes.len()).map(|_| Err(error.clone())).collect();
    }
    queued
        .into_iter()
        .map(|queued| {
            if queued {
                Ok(())
            } else {
                Err("call control was rejected by the durable outbox".into())
            }
        })
        .collect()
}

/// Pursue every due call control that is not already being pursued, without holding the
/// session mutex over relay posts.
pub(crate) async fn drain_call_outbox(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    let due = {
        let mut s = inner.lock().await;
        if !s
            .client
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, client))
        {
            return;
        }
        if s.history.call_outbox_reap(now_secs()) > 0 {
            let _ = s.persist();
        }
        s.history.call_outbox_due(now_secs())
    };
    for envelope in due {
        spawn_pursuit(inner, client, envelope);
    }
}

/// One pursuit per control: none if one is already running (it carries on, also through a
/// lock that hands its control over).
fn spawn_pursuit(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    envelope: client_core::Envelope,
) {
    let key = control_key(&envelope);
    if !pursued().lock().unwrap().insert(key.clone()) {
        return;
    }
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move {
        pursue(&inner, &client, &envelope).await;
        put_offs().lock().unwrap().remove(&key);
        pursued().lock().unwrap().remove(&key);
        handed_over().lock().unwrap().remove(&key);
    });
}

/// Post one control until the relay answers it, or it is no longer this outbox's to post.
async fn pursue(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    envelope: &client_core::Envelope,
) {
    let key = control_key(envelope);
    let handed = || handed_over().lock().unwrap().contains(&key);
    // (What a lock hands over is on the disk: `hand_over_at_lock`.)
    while !handed() && sealed_on_disk(inner).await.is_err() {
        if !still_due(inner, client, envelope).await && !handed() {
            return;
        }
        tokio::time::sleep(DISK_AGAIN).await;
    }
    may_pass(inner, client, envelope).await;
    let mut out = tokio::task::JoinSet::new();
    let mut last: Option<tokio::time::Instant> = None;
    // Not before: the relay said when.
    let mut later: Option<tokio::time::Instant> = None;
    loop {
        // Asked again after the history said no: a lock hands its controls over in the same
        // step that drops the history, so one gone from the history is either over or handed.
        if handed() {
            if envelope.expires_at.is_none_or(|at| at <= now_secs()) {
                return;
            }
        } else if !still_due(inner, client, envelope).await && !handed() {
            return;
        }
        later = later.filter(|at| *at > tokio::time::Instant::now());
        let ready = later.is_none() && last.is_none_or(|at| at.elapsed() >= AGAIN_AFTER);
        if ready && out.len() < MAX_OUT {
            let (client, envelope) = (client.clone(), envelope.clone());
            out.spawn(async move { attempt(&client, &envelope).await });
            last = Some(tokio::time::Instant::now());
        }
        // With every slot taken, the next goes when one of them gives up.
        let next = if let Some(later) = later {
            later
        } else if out.len() < MAX_OUT {
            last.map_or_else(tokio::time::Instant::now, |at| at + AGAIN_AFTER)
        } else {
            tokio::time::Instant::now() + POST_TIMEOUT
        };
        tokio::select! {
            answer = out.join_next(), if !out.is_empty() => {
                let accepted = match answer {
                    Some(Ok(Answer::Taken)) => true,
                    Some(Ok(Answer::Refused)) => false,
                    Some(Ok(Answer::Later(wait))) => {
                        let at = tokio::time::Instant::now() + wait;
                        crate::diag!("[call] the relay is busy: a control goes in {wait:?}");
                        put_offs().lock().unwrap().insert(key.clone(), at);
                        (later, last) = (Some(at), None);
                        continue;
                    }
                    _ => continue, // no answer at all
                };
                // A handed-over control is no longer in any history to settle.
                if !handed() {
                    settle(inner, client, envelope, accepted).await;
                }
                return;
            }
            () = tokio::time::sleep_until(next) => {}
            () = eng().network_back() => last = None,
        }
    }
}

/// The vault is locking: what the outbox still has to post goes out without it, and leaves
/// the vault.
///
/// Every pursuit reads the queue from the vault's history, which the lock drops — so the
/// controls a lock's own hang-up just queued (the terminal of a call that was resuming, a
/// group call's leave) would go nowhere, and the other end would wait out its window. They
/// are sealed already: posting them needs no keys. So the due ones are taken out of the
/// history — **and the vault written**, under the lock the caller holds — and pursued to the
/// end without it: until the relay answers or they expire, a pursuit already running for one
/// carrying on instead of a second. Each is posted by one pursuit, and never again after the
/// next unlock: a sealed control the receiver has already opened cannot be opened a second
/// time, and a second copy reaching it after the first was taken reads there as "a message
/// that could not be decrypted".
///
/// Called with the session lock held and the account still in place.
pub(crate) fn hand_over_at_lock(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    let Some(client) = s.client.clone() else {
        return;
    };
    let now = now_secs();
    let due = s.history.call_outbox_due(now);
    if due.is_empty() {
        return;
    }
    let taken: Vec<_> = due.iter().map(|e| (e.clone(), true)).collect();
    s.history.call_outbox_settle(&taken, now);
    let sealed = s.what_was_sealed();
    if let Err(error) = s.persist() {
        let known = sealed.is_on_disk();
        crate::diag!(
            "[call] lock: the vault could not be written ({error}): {} control(s) {}",
            due.len(),
            if known { "kept in it" } else { "not posted" }
        );
        // A restart would not know of them.
        if !known {
            return;
        }
    }
    for envelope in due {
        handed_over().lock().unwrap().insert(control_key(&envelope));
        spawn_pursuit(inner, &client, envelope);
    }
}

/// What the relay made of one attempt.
enum Answer {
    Taken,
    Refused,
    /// Too much was asked of it lately: again after this long.
    Later(Duration),
    /// None: no route, or a connection that does not answer within [`POST_TIMEOUT`].
    None,
}

async fn attempt(client: &Client, envelope: &client_core::Envelope) -> Answer {
    match tokio::time::timeout(POST_TIMEOUT, client.post_envelope(envelope)).await {
        Ok(Ok(())) => Answer::Taken,
        Ok(Err(client_core::ClientError::Status(429))) => {
            Answer::Later(crate::call::relay_busy::left(client))
        }
        Ok(Err(client_core::ClientError::Status(_))) => Answer::Refused,
        Ok(Err(_)) | Err(_) => Answer::None,
    }
}

/// Still this session's to post, and still due: not taken by the relay through another
/// path, not expired, not gone with a locked vault's history.
async fn still_due(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    envelope: &client_core::Envelope,
) -> bool {
    let s = inner.lock().await;
    s.client
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, client))
        && s.history
            .call_outbox_due(now_secs())
            .iter()
            .any(|due| control_key(due) == control_key(envelope))
}

/// The relay answered: accepted, the control is done; refused, it backs off (and gives up
/// after its last attempt) as the outbox decides.
async fn settle(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    envelope: &client_core::Envelope,
    accepted: bool,
) {
    let next_due = {
        let mut s = inner.lock().await;
        s.history
            .call_outbox_settle(&[(envelope.clone(), accepted)], now_secs());
        let next_due = s.history.call_outbox_next_due(now_secs());
        let _ = s.persist();
        next_due
    };
    if let Some(due_at) = next_due.filter(|_| !accepted) {
        schedule_call_outbox_retry(client.clone(), due_at);
    }
}
