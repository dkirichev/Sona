//! Sending: a message is recorded when the user sends it, and goes out by itself whenever it
//! can.
//!
//! [`enqueue`] writes the message into the encrypted history (`client_core::history::unsent`)
//! and returns; the thread shows it as "sending". One task per conversation ([`run`]) then
//! takes its messages in the order they were sent. Each [`round`] asks the relay, with the
//! session lock released, for the recipients' devices as they are now, and seals under the
//! lock what waits: from that write on the message's envelopes are in the durable outbox
//! (`chat_outbox`), which posts them — the same ones, however often it takes — until the relay
//! has them all. Nothing is sealed before the relay has answered, because a device linked in
//! the meantime would never get what was sealed without it; and a sealed copy that then waited
//! is not posted before its recipient's devices were looked at again.
//!
//! What fails is only what waiting cannot cure (the contact blocked or their key changed, the
//! group left, an account that is gone, a check of the key log that fails). The message then
//! stays in the thread with the reason; sending it again uses the same id, so whoever did get
//! it does not get it twice.

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::{Reuse, Settled, Unsent};

use super::off_lock::{fan_routes_to, Halt, Snapshot};
use crate::*;

/// How many of a conversation's messages may be sealed and waiting at once: the rest stay
/// typed until those are in. Bounds the outbox, and what a changed device list costs.
const SEALED_AT_ONCE: usize = 16;
/// Nothing more is sealed while the outbox holds this many envelopes.
const OUTBOX_FULL: usize = 384;
/// The longest a task waits before it asks the relay again.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long a device whose keys the relay does not hand out is asked for before the messages
/// to it fail. A device being linked is in its account's roster before it has uploaded its
/// keys: a minute or two, while its user types a password on it.
const KEYLESS_FOR: Duration = Duration::from_secs(240);
/// How long our own devices' copies of a group message wait for its members' at most: they
/// go as soon as those are in, and after this in any case.
const HOLD_OWN_SECS: u64 = 180;

/// What the user sends.
pub(crate) struct Draft {
    /// The peer's identity key, or the group's id.
    pub convo: String,
    /// The contact's name (empty for a group).
    pub username: String,
    pub group: bool,
    pub body: String,
    pub reply_to: Option<String>,
    pub attachment: Option<client_core::AttachmentRef>,
    pub forwarded: bool,
}

/// Record a message as sent by the user, in the vault: from here on it goes out by itself.
/// The caller lets go of the session and calls [`kick`].
pub(crate) fn enqueue(s: &mut Session, draft: Draft) -> Result<Unsent, String> {
    let m = prepare(s, draft)?;
    s.history.queue_unsent(m.clone());
    if let Err(e) = s.persist() {
        s.history.cancel_unsent(&m.msg_id);
        return Err(e);
    }
    Ok(m)
}

/// `draft` as a message with an id of its own, not recorded yet.
pub(crate) fn prepare(s: &Session, draft: Draft) -> Result<Unsent, String> {
    if s.history.revoked() {
        return Err("this device was unlinked from the account — relink to continue".into());
    }
    let reply = draft
        .reply_to
        .as_deref()
        .and_then(|id| quote(s, &draft, id));
    Ok(Unsent {
        msg_id: client_core::callstate::random_call_id(),
        convo: draft.convo,
        username: draft.username,
        group: draft.group,
        body: draft.body,
        reply,
        attachment: draft.attachment,
        forwarded: draft.forwarded,
        typed_at: now_secs(),
        sealed: None,
        failed: None,
        posts: Default::default(),
    })
}

/// The reply reference to `id` (its id and a short snippet), from our own copy of it — which
/// may itself still be on its way out.
fn quote(s: &Session, draft: &Draft, id: &str) -> Option<client_core::ReplyRef> {
    let stored = if draft.group {
        s.history.group_message(&draft.convo, id)
    } else {
        s.history.message(&draft.convo, id)
    };
    let body = stored
        .map(|m| m.body.as_str())
        .or_else(|| s.history.unsent_by_id(id).map(|m| m.body.as_str()))?;
    let mut preview: String = body.chars().take(80).collect();
    if body.chars().count() > 80 {
        preview.push('…');
    }
    Some(client_core::ReplyRef {
        msg_id: id.to_string(),
        preview,
    })
}

/// A conversation's task. One session's: several live in one process in the tests.
type Key = (usize, String);

struct Task {
    /// Something was sent since the round that is running started.
    again: bool,
    wake: Arc<tokio::sync::Notify>,
}

fn tasks() -> std::sync::MutexGuard<'static, HashMap<Key, Task>> {
    static TASKS: std::sync::OnceLock<StdMutex<HashMap<Key, Task>>> = std::sync::OnceLock::new();
    TASKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// There is something to send in `convo`: start its task, or tell the one running.
pub(crate) fn kick(inner: &Arc<Mutex<Session>>, convo: &str, group: bool) {
    let key = (Arc::as_ptr(inner) as usize, convo.to_string());
    let wake = {
        let mut tasks = tasks();
        if let Some(task) = tasks.get_mut(&key) {
            task.again = true;
            task.wake.notify_one();
            return;
        }
        let wake = Arc::new(tokio::sync::Notify::new());
        tasks.insert(
            key.clone(),
            Task {
                again: false,
                wake: wake.clone(),
            },
        );
        wake
    };
    let task = Running {
        key,
        inner: inner.clone(),
        group,
    };
    eng().spawn(async move { run(task, wake).await });
}

/// Take up everything that is still to be sent, typed or sealed (an unlock, a network that is
/// back, now and then): [`kick`] every conversation with something to send, and post what the
/// outbox has due.
pub(crate) async fn resume(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    let waiting = {
        let s = inner.lock().await;
        if s.account.is_none() {
            return;
        }
        s.history.unsent_convos()
    };
    for (convo, group) in waiting {
        kick(inner, &convo, group);
    }
    drain_outbox(inner, client).await;
}

/// A conversation's running task: it is off the list when this is dropped, however it ends.
struct Running {
    key: Key,
    inner: Arc<Mutex<Session>>,
    group: bool,
}

impl Running {
    /// A round begins: what is sent from here on is news.
    fn begin(&self) {
        if let Some(task) = tasks().get_mut(&self.key) {
            task.again = false;
        }
    }

    /// Nothing left to do: over, unless something was sent since the round began.
    fn end(&self) -> bool {
        let mut tasks = tasks();
        if tasks.get(&self.key).is_some_and(|t| t.again) {
            return false;
        }
        tasks.remove(&self.key);
        true
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Only if it ended some other way (a panic): `end` has let go of the name, and a new
        // task may hold it.
        if std::thread::panicking() {
            tasks().remove(&self.key);
        }
    }
}

async fn run(task: Running, wake: Arc<tokio::sync::Notify>) {
    let mut tries = 0u32;
    let mut keyless: Option<tokio::time::Instant> = None;
    loop {
        task.begin();
        let over = tokio::select! {
            over = round(
                &task.inner,
                &task.key.1,
                task.group,
                keyless.is_some_and(|since| since.elapsed() >= KEYLESS_FOR),
            ) => over,
            // Asked of a network that has gone: ask the one that is there now.
            () = network_back_for(Duration::from_secs(2)) => Round::More,
        };
        match over {
            Round::More => {
                tries = 0;
                keyless = None;
                continue;
            }
            Round::Idle => {
                if task.end() {
                    return;
                }
                continue;
            }
            Round::Later(why) => {
                if tries == 0 {
                    crate::diag!("[queue] a message waits: {why}");
                }
            }
            Round::Keyless => {
                keyless.get_or_insert_with(tokio::time::Instant::now);
            }
        }
        let wait = Duration::from_secs(1 << tries.min(5)).min(MAX_BACKOFF);
        tries += 1;
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = eng().network_back() => {}
            () = wake.notified() => {}
        }
    }
}

async fn network_back_for(after: Duration) {
    eng().network_back().await;
    tokio::time::sleep(after).await;
}

/// How a round ended.
enum Round {
    /// More to do, at once.
    More,
    /// Nothing to do here now (all sealed, or failed, or the session is over).
    Idle,
    /// The relay could not be asked: later.
    Later(String),
    /// One of the devices has no keys at the relay to open a session with.
    Keyless,
}

/// One round for `convo`: seal what is typed, and look again at the devices of what was
/// sealed a while ago. With `give_up_keyless`, a device without keys fails the message.
async fn round(
    inner: &Arc<Mutex<Session>>,
    convo: &str,
    group: bool,
    give_up_keyless: bool,
) -> Round {
    let (snap, recipients, username, multi) = {
        let mut s = inner.lock().await;
        if s.account.is_none() {
            return Round::Idle; // the next unlock starts again
        }
        for one in chat_outbox::settle_landed(&mut s) {
            settled(inner, one);
        }
        let now = now_secs();
        let stale = s
            .history
            .sealed_unsent(convo)
            .iter()
            .any(|m| m.sealed.as_ref().is_some_and(|c| c.needs_check(now)));
        if !stale && (s.history.next_unsealed(convo).is_none() || full(&s, convo)) {
            return Round::Idle;
        }
        let (recipients, username) = match recipients(&s, convo, group) {
            Ok(to) => to,
            Err(why) => {
                fail(inner, &mut s, convo, group, &why);
                return Round::Idle;
            }
        };
        let Ok(snap) = Snapshot::take(&s) else {
            return Round::Idle;
        };
        (snap, recipients, username, s.multi_device)
    };
    if !multi {
        // One copy, to the contact's own mailbox: for a relay that is known not to know of
        // devices. While it has not said, the other devices would be left out.
        let known = inner.lock().await.prefs.relay_multi_device.is_some();
        if !known {
            let Some(multi) = super::unlock_steps::probe_multi_device(&snap.client).await else {
                return Round::Later("the relay's capabilities are not known yet".into());
            };
            let mut s = inner.lock().await;
            if snap.holds(&s).is_ok() {
                super::unlock_steps::remember_multi_device(&mut s, multi);
            }
            return Round::More;
        }
        if group {
            // Not one this build queues (`cmd::groups`): the relay is another one now.
            return Round::Later("this relay does not know of devices".into());
        }
    }
    if !group {
        // A session the contact can no longer open is replaced before anything is sealed to it.
        cmd::session_heal::auto_reset_if_dead(inner, &username, convo).await;
    }
    let (routes, mut s) = if multi {
        match fan_routes_to(inner, &snap, &recipients, Reuse::IfUnchanged).await {
            Ok((routes, s)) => (Some(routes), s),
            Err(halt) => return halted(inner, &snap, convo, group, halt).await,
        }
    } else {
        match open_session(inner, &snap, &username, convo).await {
            Ok(s) => (None, s),
            Err(halt) => return halted(inner, &snap, convo, group, halt).await,
        }
    };
    // Changed while the relay was asked?
    if let Err(why) = recipients_unchanged(&s, convo, group, &recipients) {
        return match why {
            Some(why) => {
                fail(inner, &mut s, convo, group, &why);
                Round::Idle
            }
            None => Round::More,
        };
    }
    if let Some(routes) = &routes {
        if !group && routes.primary_key(&username) != Some(convo) {
            fail(inner, &mut s, convo, group, &key_changed(&username));
            return Round::Idle;
        }
        let me = s.history.self_device_id();
        let keyless = s
            .account
            .as_ref()
            .and_then(|a| why_keyless(&routes.missing_of(&snap.client, a, &me), a.account_id()));
        if let Some(why) = keyless {
            if !give_up_keyless {
                return Round::Keyless;
            }
            fail(inner, &mut s, convo, group, &why);
            return Round::Idle;
        }
    }
    let sealed = seal(inner, &mut s, &snap, routes.as_ref(), convo, &username);
    let more = s.history.next_unsealed(convo).is_some() && !full(&s, convo);
    drop(s);
    if sealed {
        spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
    }
    if more {
        Round::More
    } else {
        Round::Idle
    }
}

/// Enough of `convo` is sealed and waiting: more once some of it is in ([`settled`]).
fn full(s: &Session, convo: &str) -> bool {
    let waiting = s.history.sealed_waiting(convo);
    waiting >= SEALED_AT_ONCE || (waiting > 0 && s.history.outbox_len() >= OUTBOX_FULL)
}

/// Seal, under the session lock, with no network: the devices of what is sealed already
/// compared with `routes`, then what is typed. Written to disk before it returns true (there
/// is something to post).
fn seal(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    snap: &Snapshot,
    routes: Option<&client_core::multidevice::FanRoutes>,
    convo: &str,
    username: &str,
) -> bool {
    let now = now_secs();
    let sender = own_sender_key(s);
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return false;
    };
    let history = &mut sess.history;
    let mut done = Vec::new();
    let mut any = false;
    // Copies were sealed for these.
    let mut newly = Vec::new();
    for m in history.sealed_unsent(convo) {
        any = true;
        let again = m.to_be_compared();
        // A disappearing message's time starts when it goes.
        let m = match history.renew_unsent(&m.msg_id, now) {
            client_core::history::Renewed::No => m,
            client_core::history::Renewed::Unsealed => continue, // sealed again below
            client_core::history::Renewed::TheRest => match history.unsent_by_id(&m.msg_id) {
                Some(m) => m.clone(),
                None => continue,
            },
        };
        let (gone, copies) = match copies_for(snap, routes, account, history, &m, username) {
            // (With no routes there is one mailbox, and no list of devices to compare.)
            Ok(new) if routes.is_none() => (Vec::new(), new.copies),
            Ok(new) => (new.gone, new.copies),
            Err(e) if history.unsent_copies_wait(&m.msg_id) => {
                crate::diag!("[queue] a waiting message goes as it was sealed: {e}");
                (Vec::new(), client_core::history::SealedCopies::none())
            }
            // One sent again, with no copy left to go: this is not "out".
            Err(e) => {
                could_not_seal(history, &m, &e.to_string());
                continue;
            }
        };
        if !(copies.theirs.is_empty() && copies.ours.is_empty()) {
            newly.push(m.msg_id.clone());
        }
        let own_at = now + client_core::multidevice::self_sync_jitter_secs();
        done.extend(history.recheck_unsent(&m.msg_id, &gone, copies, own_at, now));
        // The relay may have it from before, in its old words, and take this for a repeat: the
        // words it has now follow it.
        let words = history
            .message(convo, &m.msg_id)
            .filter(|stored| again && stored.edited)
            .map(|stored| stored.body.clone());
        if let Some(words) = words {
            let contact = contact_for(username, convo);
            match snap
                .client
                .prepare_edit(account, &contact, &m.msg_id, &words)
            {
                Ok(edit) => history.outbox_push(vec![edit], 0),
                Err(e) => crate::diag!("[queue] an edit could not be sealed: {e}"),
            }
        }
    }
    let sealed_before = newly.len();
    while history.sealed_waiting(convo) < SEALED_AT_ONCE {
        let Some(m) = history.next_unsealed(convo).cloned() else {
            break;
        };
        if newly.len() > sealed_before && history.outbox_len() >= OUTBOX_FULL {
            break;
        }
        any = true;
        match copies_for(snap, routes, account, history, &m, username) {
            Ok(new) => {
                let own_at = if m.group {
                    now + HOLD_OWN_SECS
                } else {
                    now + client_core::multidevice::self_sync_jitter_secs()
                };
                done.extend(history.seal_unsent(&m.msg_id, &sender, new.copies, own_at));
                newly.push(m.msg_id);
            }
            Err(e) => could_not_seal(history, &m, &e.to_string()),
        }
    }
    if any {
        if let Err(e) = s.persist() {
            // Nothing sealed may be posted that a restart would not know about: its keys would
            // be used a second time.
            crate::diag!("[queue] the vault was not written: {e}");
            for id in &newly {
                s.history
                    .fail_one_unsent(id, &format!("could not be saved: {e}"));
            }
            eng().emit("sync", ());
            return false;
        }
    }
    for one in done {
        settled(inner, one);
    }
    any
}

/// Copies of `m` for the devices it has none for yet: those in `routes`, or, with none, the
/// contact's one mailbox (a relay that does not know of devices).
fn copies_for(
    snap: &Snapshot,
    routes: Option<&client_core::multidevice::FanRoutes>,
    account: &mut Account,
    history: &mut History,
    m: &Unsent,
    username: &str,
) -> client_core::Result<client_core::multidevice::SealedUnsent> {
    match routes {
        Some(routes) => snap
            .client
            .seal_unsent(routes, account, history, m, username),
        None => {
            let contact = contact_for(username, &m.convo);
            snap.client
                .seal_unsent_single(account, history, m, &contact)
        }
    }
}

fn could_not_seal(history: &mut History, m: &Unsent, why: &str) {
    crate::diag!("[queue] a message could not be sealed: {why}");
    history.fail_one_unsent(&m.msg_id, why);
    let in_doubt = history
        .unsent_by_id(&m.msg_id)
        .is_some_and(Unsent::in_doubt);
    tell_failed(&m.convo, m.group, in_doubt, why);
    eng().emit("sync", ());
}

/// The key a group message of ours is filed under: the account's primary one, so that it is
/// ours on every one of our devices.
pub(crate) fn own_sender_key(s: &Session) -> String {
    s.history
        .self_primary_key()
        .map(str::to_string)
        .or_else(|| s.account.as_ref().map(|a| a.ratchet_ref().identity_key()))
        .unwrap_or_default()
}

/// Whose devices a message to `convo` goes to — their usernames, and for a contact its own —
/// or why it cannot go there.
fn recipients(s: &Session, convo: &str, group: bool) -> Result<(Vec<String>, String), String> {
    if s.history.revoked() {
        return Err("this device was unlinked from the account — relink to continue".into());
    }
    if group {
        let g = s
            .history
            .group(convo)
            .ok_or("this group is no longer here")?;
        cmd::groups::ensure_in_group(g)?;
        let members = g.members.iter().map(|m| m.username.clone()).collect();
        return Ok((members, String::new()));
    }
    // The name it was sent to, while that is still theirs (a rename we heard of moves the
    // pin; one we missed can leave two names on one key).
    let sent_to = s
        .history
        .unsent()
        .iter()
        .rev()
        .find(|m| m.convo == convo && m.failed.is_none())
        .map(|m| m.username.clone())
        .filter(|name| s.history.pinned_contact_key(name) == Some(convo));
    let username = sent_to
        .or_else(|| s.history.username_for_peer(convo))
        .ok_or("they are no longer in your contacts")?;
    if s.history.peer_blocked(convo) {
        return Err(format!("{username} is blocked — unblock them to send"));
    }
    Ok((vec![username.clone()], username))
}

/// Are `recipients` still whom `convo` goes to? `Err(None)`: others now; `Err(Some(why))`:
/// nobody.
fn recipients_unchanged(
    s: &Session,
    convo: &str,
    group: bool,
    was: &[String],
) -> Result<(), Option<String>> {
    match recipients(s, convo, group) {
        Ok((now, _)) if now == was => Ok(()),
        Ok(_) => Err(None),
        Err(why) => Err(Some(why)),
    }
}

/// The relay hands out no keys for the `missing` devices (each with whose it is), so nothing can
/// be sealed for them: whose they are, and what to do about it. Ours first — that the user can
/// change. An unfinished link is the usual reason, not the only one: it says "if".
fn why_keyless(
    missing: &[(&str, client_core::multidevice::DeviceRoute)],
    me: &str,
) -> Option<String> {
    let ours = missing.iter().find(|(name, _)| *name == me);
    let (name, device) = ours.or(missing.first())?;
    Some(if ours.is_some() {
        // As Settings → Devices names it.
        let id: String = device.device_id.chars().take(10).collect();
        format!(
            "the relay has no keys for your own device {id}… — if you never finished linking it, \
             finish it there, or revoke it in Settings → Devices on your primary device"
        )
    } else {
        format!(
            "the relay has no keys for one of {name}'s devices — send it again once they have \
             finished linking it"
        )
    })
}

fn key_changed(username: &str) -> String {
    format!("{username}'s security code changed — check it before you send again")
}

/// The relay's part of a round did not work out.
async fn halted(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    convo: &str,
    group: bool,
    halt: Halt,
) -> Round {
    match halt {
        Halt::Over(_) => Round::Idle,
        Halt::Later(why) => Round::Later(why),
        Halt::Never(why) => {
            let mut s = inner.lock().await;
            if snap.holds(&s).is_ok() {
                fail(inner, &mut s, convo, group, &why);
            }
            Round::Idle
        }
    }
}

/// Everything waiting in `convo` fails, for a reason that waiting does not cure.
pub(crate) fn fail(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    convo: &str,
    group: bool,
    why: &str,
) {
    let failed = s.history.fail_unsent(convo, why);
    let _ = s.persist();
    crate::diag!("[queue] {} message(s) will not go out: {why}", failed.len());
    if !failed.is_empty() {
        let in_doubt = |id: &String| s.history.unsent_by_id(id).is_some_and(Unsent::in_doubt);
        tell_failed(convo, group, failed.iter().all(in_doubt), why);
    }
    eng().emit("sync", ());
    changed().notify_waiters();
    // What waited behind its copies for the same devices.
    if let Some(client) = s.client.clone() {
        spawn_outbox_drain(inner.clone(), client, 0);
    }
}

/// Messages of `convo` have failed. `in_doubt`: each of them may have got to someone all the
/// same ([`Unsent::in_doubt`]).
fn tell_failed(convo: &str, group: bool, in_doubt: bool, why: &str) {
    eng().emit(
        "send_failed",
        serde_json::json!({ "convo": convo, "group": group, "why": why, "in_doubt": in_doubt }),
    );
    changed().notify_waiters();
}

/// On a relay without multi-device: a session with the contact itself, opened if there is
/// none (the relay asked with the lock released). The lock is held on return.
async fn open_session<'a>(
    inner: &'a Arc<Mutex<Session>>,
    snap: &Snapshot,
    username: &str,
    peer: &str,
) -> Result<tokio::sync::MutexGuard<'a, Session>, Halt> {
    let (me, my_key) = {
        let s = inner.lock().await;
        snap.holds(&s).map_err(Halt::Over)?;
        let account = s
            .account
            .as_ref()
            .ok_or_else(|| Halt::Over("locked".into()))?;
        let ratchet = account.ratchet_ref();
        if ratchet.has_session(peer) {
            return Ok(s);
        }
        (account.account_id().to_string(), ratchet.identity_key())
    };
    let found = match snap.client.discover_as(&my_key, username).await {
        Ok(found) => found,
        Err(e) => return Err(snap.why(e, &me).await),
    };
    if found.identity_key != peer {
        return Err(Halt::Never(key_changed(username)));
    }
    let mut s = inner.lock().await;
    snap.holds(&s).map_err(Halt::Over)?;
    let account = s
        .account
        .as_mut()
        .ok_or_else(|| Halt::Over("locked".into()))?;
    snap.client.start_session(account, &found)?;
    s.persist().map_err(Halt::Never)?;
    Ok(s)
}

/// A message's way out ended: tell the page, and whoever waits for it ([`outcome`]); take up
/// what waited behind it.
pub(crate) fn settled(inner: &Arc<Mutex<Session>>, one: Settled) {
    match one {
        Settled::Out(m) => {
            eng().emit("sync", ());
            changed().notify_waiters();
            kick(inner, &m.convo, m.group);
            let inner = inner.clone();
            eng().spawn(async move {
                let (client, username) = {
                    let s = inner.lock().await;
                    (s.client.clone(), s.history.username_for_peer(&m.convo))
                };
                if let Some(username) = username {
                    // A session with them provably exists now: make sure they have our
                    // picture.
                    cmd::contacts::spawn_profile_reconcile(inner.clone(), username);
                }
                // A group message's copies to our own devices waited for this.
                if let Some(client) = client.filter(|_| m.group) {
                    drain_outbox(&inner, &client).await;
                }
            });
        }
        Settled::Failed(m) => {
            let why = m.failed.clone().unwrap_or_default();
            tell_failed(&m.convo, m.group, m.in_doubt(), &why);
            eng().emit("sync", ());
        }
    }
}

/// Some message's state changed.
fn changed() -> &'static tokio::sync::Notify {
    static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &CHANGED
}

/// What became of a message sent a moment ago.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Out,
    Failed(String),
    /// Still waiting: it goes out by itself.
    Waiting,
}

/// Wait up to `within` for `msg_id` to be out or fail — for a caller whose process may not
/// live much longer than its answer (a reply from a notification).
pub(crate) async fn outcome(
    inner: &Arc<Mutex<Session>>,
    msg_id: &str,
    within: Duration,
) -> Outcome {
    let end = tokio::time::Instant::now() + within;
    loop {
        let changed = changed().notified();
        {
            let s = inner.lock().await;
            if s.account.is_none() {
                return Outcome::Waiting;
            }
            match s.history.unsent_by_id(msg_id) {
                None => return Outcome::Out,
                Some(m) => {
                    if let Some(why) = &m.failed {
                        return Outcome::Failed(why.clone());
                    }
                }
            }
        }
        // (A change between the look and the wait is seen at the next tick.)
        let tick = tokio::time::Instant::now() + Duration::from_millis(500);
        tokio::select! {
            () = changed => {}
            () = tokio::time::sleep_until(tick.min(end)) => {
                if tokio::time::Instant::now() >= end {
                    return Outcome::Waiting;
                }
            }
        }
    }
}

/// Send a failed message again: the same message, under the same id.
#[tauri::command]
pub async fn retry_send(state: tauri::State<'_, AppState>, msg_id: String) -> Result<(), String> {
    retry_send_inner(&state.inner, &msg_id).await
}

pub(crate) async fn retry_send_inner(
    inner: &Arc<Mutex<Session>>,
    msg_id: &str,
) -> Result<(), String> {
    let (convo, group) = {
        let mut s = inner.lock().await;
        if s.account.is_none() {
            return Err("locked".into());
        }
        let Some(to) = s.history.retry_unsent(msg_id, now_secs()) else {
            return Ok(()); // out, or on its way, already
        };
        s.persist()?;
        to
    };
    kick(inner, &convo, group);
    Ok(())
}

#[cfg(test)]
#[path = "queue_devices_tests.rs"]
mod queue_devices_tests;
#[cfg(test)]
#[path = "queue_tests.rs"]
mod queue_tests;
#[cfg(test)]
#[path = "queue_writes_tests.rs"]
mod queue_writes_tests;
