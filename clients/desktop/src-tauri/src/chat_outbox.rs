//! The durable outbox's posts: a message's sealed copies, our own devices' copies of it,
//! receipts and edits behind them — everything that must reach a device in the order it was
//! sealed.
//!
//! **One task per mailbox** ([`work`]) posts that mailbox's queue, oldest first, one envelope
//! at a time, and holds its line while it does (`client_core::MailboxLine`). An envelope that
//! did not get in stays first: nothing sealed after it goes before it, or its device might no
//! longer be able to open it. Between two posts the queue is read again, so what the user
//! deleted while it waited is not posted.
//!
//! An envelope leaves the queue when the relay has it. Until then the same envelope is posted
//! again — after a refusal for rate when the relay says, after a post that did not get
//! through with a backoff or as soon as there is a sign the network is back, after a restart
//! at the next unlock. The relay knows a repeat by its id, so a post that landed although it
//! seemed not to delivers nothing twice.
//!
//! **What must be on the disk, and when.** An envelope before it is posted: whoever queues one
//! sees to that ([`Session::change`], or `persist`), and a task that finds it here before it is
//! there waits for it. That the relay has it need not be there at once: a kill before then has
//! it posted again, which the relay knows for a repeat (for an hour). The vault and the history
//! are written whole each time, so this is written once for everything that is on its way
//! together, by the last task to finish, not once for every device of every recipient.
//!
//! **A lock** drops the history, and the queue with it. What was due then is sealed already and
//! needs no key to be posted, so the tasks finish it from a copy handed to them
//! ([`hand_over_at_lock`]), by the same rules: in order, one held back for its size first in its
//! line, again after a refusal or a post that did not get through — for three minutes
//! (`client_core::history::AFTER_LOCK_SECS`), which is longer than anything waits on a network
//! that is there. Nobody can look at the recipient's devices meanwhile; a message for which that
//! was due is looked at again at the unlock, before it counts as out. What lands is remembered
//! and taken off the queue then ([`landed`]); everything else is still in the vault's. If the
//! process ends first, so does this: the whole queue is on the disk, the next unlock posts it,
//! and the relay knows what it has.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::{Envelope, Posted, Settled};

use crate::*;

/// The longest the outbox on the disk holds an envelope that the relay has (see the module
/// docs).
const WRITE_OFF_WITHIN: Duration = Duration::from_secs(2);
/// The longest wait between two tries of a mailbox whose posts do not get through.
const MAX_BACKOFF_SECS: u64 = 30;
/// The wait between two tries while the vault is locked. (Short: an unlock finds the mailbox
/// taken until it is over.)
const LOCKED_RETRY: Duration = Duration::from_secs(3);
/// A post still out this long after a sign that the network is back was written into the
/// network that went: it is given up and made again.
const STALE_POST: Duration = Duration::from_secs(2);

/// A mailbox as one session's client posts to it. (Several sessions live in one process in the
/// tests.)
type Box_ = (usize, String);

fn key(client: &Arc<Client>, mailbox: &str) -> Box_ {
    (Arc::as_ptr(client) as usize, mailbox.to_string())
}

/// The mailboxes a task is posting to.
fn working() -> &'static StdMutex<HashSet<Box_>> {
    static WORKING: std::sync::OnceLock<StdMutex<HashSet<Box_>>> = std::sync::OnceLock::new();
    WORKING.get_or_init(Default::default)
}

/// A mailbox's queue, taken by one task until this is dropped. Taken and dropped with the
/// session lock held wherever the queue still matters: whoever queues something then either
/// is seen by the task or finds the mailbox free.
struct Shift(Box_);

impl Shift {
    fn take(client: &Arc<Client>, mailbox: &str) -> Option<Self> {
        let k = key(client, mailbox);
        let free = lock(working()).insert(k.clone());
        // (Not `then_some`: a `Shift` made and dropped would free the other task's mailbox.)
        free.then(|| Self(k))
    }
}

impl Drop for Shift {
    fn drop(&mut self) {
        lock(working()).remove(&self.0);
    }
}

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Is a task of `client`'s at some mailbox?
fn at_work(client: &Arc<Client>) -> bool {
    let me = Arc::as_ptr(client) as usize;
    lock(working()).iter().any(|(c, _)| *c == me)
}

/// A task of `client`'s has let go of its mailbox. If it was the last at work, and nothing is
/// about to be posted, it is time to take what the relay took off the disk's outbox too.
fn time_to_write_off(s: &Session, client: &Arc<Client>) -> bool {
    !at_work(client) && s.history.outbox_mailboxes_due(now_secs()).is_empty()
}

/// Envelopes (mailbox, id) the relay took while no session was there to take them off its
/// outbox, and when: a lock came between the post and its answer, or before the post. Without
/// this the next unlock posted them a second time.
type Landed = HashMap<(String, String), u64>;

fn landed() -> &'static StdMutex<Landed> {
    static LANDED: std::sync::OnceLock<StdMutex<Landed>> = std::sync::OnceLock::new();
    LANDED.get_or_init(Default::default)
}

/// The relay took `env`, and there is no session to write it down in.
fn has_landed(env: &Envelope) {
    let which = (env.to.as_str().to_string(), env.msg_id.clone());
    lock(landed()).insert(which, now_secs());
}

/// What a lock left each mailbox's task to finish: envelopes, oldest first, and until when
/// each may still go.
type Handed = HashMap<Box_, VecDeque<(Envelope, u64)>>;

fn handed() -> &'static StdMutex<Handed> {
    static HANDED: std::sync::OnceLock<StdMutex<Handed>> = std::sync::OnceLock::new();
    HANDED.get_or_init(Default::default)
}

/// The vault is locking: what is due goes out without it (see the module docs). Called with
/// the session lock held and the account still in place.
pub(crate) fn hand_over_at_lock(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    let Some(client) = s.client.clone() else {
        return;
    };
    cmd::owed::seal_all(s, &client);
    // What was taken off the queue since it was last written stays off it; and what was sealed
    // and never got to the disk must not be posted.
    if s.persist().is_err() && !s.what_was_sealed().is_on_disk() {
        return;
    }
    let me = Arc::as_ptr(&client) as usize;
    let now = now_secs();
    // Our own devices' copies do not sit out their jitter: it would last until the next unlock.
    s.history.outbox_hurry(None, now);
    let mut handed = lock(handed());
    handed.retain(|(c, _), _| *c != me);
    for mailbox in s.history.outbox_mailboxes_due(now) {
        let queue = s.history.outbox_ready(&mailbox, now);
        handed.insert(key(&client, &mailbox), queue.into());
        if let Some(shift) = Shift::take(&client, &mailbox) {
            eng().spawn(work(inner.clone(), client.clone(), shift));
        }
    }
}

/// What is queued for `mailbox` and not in yet, oldest first — through a lock as well, for as
/// long as its task has it.
pub(crate) fn waiting_for(s: &Session, client: &Arc<Client>, mailbox: &str) -> Vec<Envelope> {
    if !is_current(s, client) {
        return Vec::new();
    }
    if s.account.is_some() {
        return s.history.outbox_for(mailbox);
    }
    let handed = lock(handed());
    let queue = handed.get(&key(client, mailbox));
    queue
        .into_iter()
        .flatten()
        .map(|(e, _)| e.clone())
        .collect()
}

/// The next envelope a locked vault left for this task; `done` is the last one it posted.
fn next_handed(k: &Box_, done: Option<&Envelope>) -> Option<Envelope> {
    let mut handed = lock(handed());
    let queue = handed.get_mut(k)?;
    if let Some(done) = done {
        queue.retain(|(env, _)| env.msg_id != done.msg_id);
    }
    let now = now_secs();
    match queue.front() {
        Some((env, until)) if now <= *until => Some(env.clone()),
        // One past its time stops the rest: they were sealed after it.
        _ => {
            handed.remove(k);
            None
        }
    }
}

/// Take off `s`'s outbox what landed while it was locked. Returns what that settled.
pub(crate) fn settle_landed(s: &mut Session) -> Vec<Settled> {
    let mut landed = lock(landed());
    if landed.is_empty() {
        return Vec::new();
    }
    let here: Vec<(Envelope, u64)> = landed
        .iter()
        .filter_map(|((to, id), at)| Some((s.history.outbox_item(to, id)?, *at)))
        .collect();
    if here.is_empty() {
        return Vec::new();
    }
    let mut settled = Vec::new();
    for (env, at) in &here {
        landed.remove(&(env.to.as_str().to_string(), env.msg_id.clone()));
        settled.extend(s.history.outbox_landed(env, *at, now_secs()));
    }
    let _ = s.persist();
    settled
}

/// Post what the outbox has due, mailbox by mailbox; returns once each mailbox this started
/// on has nothing more due or could not be posted to. A mailbox already being posted to is
/// left to that task, which finds what was queued meanwhile.
pub(crate) async fn drain_outbox(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    drain_call_outbox(inner, client).await;
    let (shifts, settled) = {
        let mut s = inner.lock().await;
        // A client replaced meanwhile (another relay, a proxy turned on) posts nothing more.
        if !is_current(&s, client) || s.account.is_none() {
            return;
        }
        let settled = settle_landed(&mut s);
        cmd::owed::seal_all(&mut s, client);
        let now = now_secs();
        if let Some(at) = s.history.outbox_next_due(now) {
            again(inner, client, at, false);
        }
        let shifts: Vec<_> = s
            .history
            .outbox_mailboxes_due(now)
            .into_iter()
            .filter_map(|mailbox| Shift::take(client, &mailbox))
            .collect();
        (shifts, settled)
    };
    for one in settled {
        cmd::queue::settled(inner, one);
    }
    let mut at_work = tokio::task::JoinSet::new();
    for shift in shifts {
        at_work.spawn(work(inner.clone(), client.clone(), shift));
    }
    while at_work.join_next().await.is_some() {}
}

/// Post one mailbox's queue until nothing of it is due, or a post does not get through.
async fn work(inner: Arc<Mutex<Session>>, client: Arc<Client>, shift: Shift) {
    let mailbox = shift.0 .1.clone();
    let line = client.mailbox_line(&mailbox).await;
    // The last post's envelope, and what the relay said to it.
    let mut last: Option<(Envelope, Result<(), String>)> = None;
    // It was posted while the vault was locked: nobody had looked at its recipient's devices.
    let mut last_locked = false;
    loop {
        let mut settled = None;
        let (env, sealed) = {
            let mut s = inner.lock().await;
            if !is_current(&s, &client) {
                // Replaced (another route or relay): its posts are over, but what it got in
                // is in.
                let settled = match last.take() {
                    Some((env, Ok(()))) if s.account.is_some() => {
                        let settled = s.history.outbox_accepted(&env);
                        let _ = s.persist();
                        settled
                    }
                    Some((env, Ok(()))) => {
                        has_landed(&env);
                        None
                    }
                    _ => None,
                };
                drop(shift);
                drop(s);
                if let Some(one) = settled {
                    cmd::queue::settled(&inner, one);
                }
                return;
            }
            if s.account.is_none() {
                let done = match last.take() {
                    Some((env, Ok(()))) => {
                        has_landed(&env);
                        Some(env)
                    }
                    // Refused for good: said at the next unlock, when it is refused again.
                    Some((_, Err(_))) => {
                        lock(handed()).remove(&shift.0);
                        None
                    }
                    None => None,
                };
                let Some(env) = next_handed(&shift.0, done.as_ref()) else {
                    drop(shift);
                    return;
                };
                drop(s);
                last = post_locked(&client, &line, env).await;
                last_locked = true;
                continue;
            }
            if let Some((env, answer)) = last.take() {
                settled = match answer {
                    Ok(()) if last_locked => {
                        let now = now_secs();
                        s.history.outbox_landed(&env, now, now)
                    }
                    Ok(()) => s.history.outbox_accepted(&env),
                    Err(why) => s.history.outbox_refused(&env, &why),
                };
                // With the last task to finish, or — some post is taking its time — by itself.
                s.change_for_later().soon(&inner, WRITE_OFF_WITHIN);
            }
            cmd::owed::seal_next(&mut s, &client, &mailbox);
            last_locked = false;
            let now = now_secs();
            let next = s.history.outbox_next(&mailbox, now);
            // One that waited so long that its recipient may have other devices by now is not
            // posted before that has been looked at (a round of its conversation's task).
            let check = next
                .as_ref()
                .and_then(|env| s.history.unsent_needs_check(env, now));
            let large = next.as_ref().filter(|_| check.is_none());
            if let Some(wait) = large.and_then(|env| {
                crate::large_posts::wait(&client, env, crate::large_posts::in_call(&s))
            }) {
                drop(s);
                if let Some(one) = settled {
                    cmd::queue::settled(&inner, one);
                }
                crate::large_posts::held(&client, &mailbox, wait).await;
                continue;
            }
            match next.filter(|_| check.is_none()) {
                Some(env) => {
                    s.history.outbox_posting(&env);
                    (env, s.what_was_sealed())
                }
                None => {
                    if let Some(at) = s.history.outbox_next_due(now) {
                        again(&inner, &client, at, false);
                    }
                    // Let go in the same hold of the session that found nothing (see `Shift`),
                    // and write before the message is said to be out: whoever waits to hear that
                    // may end the process.
                    drop(shift);
                    let taken = time_to_write_off(&s, &client).then(|| s.all_changes());
                    let owed = if s.history.outbox_holds(&mailbox) {
                        Vec::new()
                    } else {
                        cmd::owed::rest(&mut s, &mailbox)
                    };
                    let untold = s.owed.changes;
                    drop(s);
                    for (convo, group) in owed {
                        cmd::queue::kick(&inner, &convo, group);
                    }
                    if untold {
                        cmd::changes::kick(&inner);
                    }
                    if let Some(taken) = taken {
                        let _ = taken.on_disk(&inner).await;
                    }
                    if let Some(one) = settled {
                        cmd::queue::settled(&inner, one);
                    }
                    if let Some((convo, group)) = check {
                        cmd::queue::kick(&inner, &convo, group);
                    }
                    return;
                }
            }
        };
        if let Some(one) = settled {
            cmd::queue::settled(&inner, one);
        }
        let posted = tokio::select! {
            posted = post(&inner, &client, &line, &env, &sealed) => Some(posted),
            () = network_back_for(STALE_POST) => None,
        };
        let may_be_in = posted.as_ref().is_none_or(Posted::may_be_in);
        if !matches!(posted, Some(Posted::In | Posted::Refused(_))) {
            let mut s = inner.lock().await;
            s.history.outbox_unanswered(&env, may_be_in);
        }
        match posted {
            Some(Posted::In) => {
                lost(&client, false);
                last = Some((env, Ok(())));
            }
            Some(Posted::Refused(e)) => {
                crate::diag!("[outbox] the relay will not take an envelope: {e}");
                let why = match e {
                    client_core::ClientError::Status(413) => {
                        client_core::ClientError::TooLong.to_string()
                    }
                    e @ client_core::ClientError::TooLong => e.to_string(),
                    e => format!("the relay refused it: {e}"),
                };
                last = Some((env, Err(why)));
            }
            // Still first, still this task's; posted again when the relay's window opens.
            Some(Posted::Later(wait)) => client.wait_for_the_relay(wait).await,
            Some(Posted::TooMuch(wait)) => tokio::time::sleep(wait).await,
            Some(Posted::Lost(e)) => {
                let times = lost(&client, true);
                if times == 1 {
                    crate::diag!("[outbox] a post did not get through, trying again: {e}");
                }
                let s = inner.lock().await;
                if s.account.is_none() {
                    // Locked meanwhile: what the lock left is this task's to go on with.
                    drop(s);
                    locked_pause().await;
                    continue;
                }
                drop(shift);
                drop(s);
                let wait = 2u64.saturating_pow(times.min(6)).min(MAX_BACKOFF_SECS);
                again(&inner, &client, now_secs() + wait, true);
                return;
            }
            // Made again at once, on the network that is there now.
            None => {}
        }
    }
}

/// With the vault locked: post `env`, the first a lock left for `line`'s mailbox, or let what it
/// has to wait for pass. The relay's answer, if there was one.
async fn post_locked(
    client: &Arc<Client>,
    line: &client_core::MailboxLine,
    env: Envelope,
) -> Option<(Envelope, Result<(), String>)> {
    if let Some(wait) = crate::large_posts::wait(client, &env, false) {
        crate::large_posts::held(client, env.to.as_str(), wait).await;
        return None;
    }
    let posted = tokio::select! {
        posted = client.post_next(line, &env) => posted,
        () = network_back_for(STALE_POST) => return None,
    };
    match posted {
        Posted::In => return Some((env, Ok(()))),
        Posted::Refused(e) => return Some((env, Err(e.to_string()))),
        Posted::Later(wait) => client.wait_for_the_relay(wait).await,
        Posted::TooMuch(wait) => tokio::time::sleep(wait).await,
        Posted::Lost(_) => locked_pause().await,
    }
    None
}

/// Between two tries with the vault locked.
async fn locked_pause() {
    tokio::select! {
        () = tokio::time::sleep(LOCKED_RETRY) => {}
        () = eng().network_back() => {}
    }
}

/// Post `env`, once it is on the disk.
async fn post(
    inner: &Arc<Mutex<Session>>,
    client: &Client,
    line: &client_core::MailboxLine,
    env: &Envelope,
    sealed: &crate::saving::Change,
) -> Posted {
    match sealed.on_disk(inner).await {
        Ok(()) => client.post_next(line, env).await,
        Err(e) => Posted::Lost(client_core::ClientError::Protocol(format!(
            "not saved: {e}"
        ))),
    }
}

/// Until `after` a sign that the network is back.
async fn network_back_for(after: Duration) {
    eng().network_back().await;
    tokio::time::sleep(after).await;
}

/// How many posts in a row did not get through, counting this one (`did_not`); a post that
/// got an answer starts the count again.
fn lost(client: &Arc<Client>, did_not: bool) -> u32 {
    static LOST: std::sync::OnceLock<StdMutex<HashMap<usize, u32>>> = std::sync::OnceLock::new();
    let mut counts = lock(LOST.get_or_init(Default::default));
    let me = Arc::as_ptr(client) as usize;
    if !did_not {
        counts.remove(&me);
        return 0;
    }
    let n = counts.entry(me).or_default();
    *n += 1;
    *n
}

/// Drain again at `at` (unix seconds) — sooner, for a `retry`, if there is a sign the network
/// is back. One timer per client: a later one than what is set already is not needed, that
/// drain sets the next.
fn again(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, at: u64, retry: bool) {
    type Timers = HashMap<(usize, bool), u64>;
    static SET: std::sync::OnceLock<StdMutex<Timers>> = std::sync::OnceLock::new();
    fn set() -> &'static StdMutex<Timers> {
        SET.get_or_init(Default::default)
    }
    let me = (Arc::as_ptr(client) as usize, retry);
    {
        let mut timers = lock(set());
        if timers.get(&me).is_some_and(|t| *t <= at) {
            return;
        }
        timers.insert(me, at);
    }
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move {
        let wait = tokio::time::sleep(Duration::from_secs(at.saturating_sub(now_secs())));
        if retry {
            tokio::select! {
                () = wait => {}
                () = eng().network_back() => {}
            }
        } else {
            wait.await;
        }
        {
            let mut timers = lock(set());
            if timers.get(&me) == Some(&at) {
                timers.remove(&me);
            }
        }
        drain_outbox(&inner, &client).await;
    });
}

/// Start a drain after `delay_secs`. The outbox is durable: if this task never runs (app
/// killed), the next unlock's drain posts it instead.
pub(crate) fn spawn_outbox_drain(inner: Arc<Mutex<Session>>, client: Arc<Client>, delay_secs: u64) {
    eng().spawn(async move {
        tokio::time::sleep(Duration::from_secs(delay_secs)).await;
        drain_outbox(&inner, &client).await;
    });
}

/// What was sealed for our own other devices just now goes after its delay
/// (`client_core::multidevice::self_sync_delay`).
pub(crate) fn spawn_own_copies(inner: Arc<Mutex<Session>>, client: Arc<Client>) {
    eng().spawn(async move {
        tokio::time::sleep(client_core::multidevice::self_sync_delay()).await;
        inner.lock().await.history.outbox_hurry(None, now_secs());
        drain_outbox(&inner, &client).await;
    });
}
