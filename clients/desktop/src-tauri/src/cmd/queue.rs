//! Sending: a message is recorded when the user sends it, and goes out by itself whenever it
//! can.
//!
//! [`enqueue`] puts the message into the encrypted history (`client_core::history::unsent`), and
//! once that is on the disk its sender is told; the thread shows it as "sending". One task per conversation ([`run`]) then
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

use super::off_lock::{fan_routes_to, Halt, Snapshot, To};
use super::outcome::{changed, emit_failed, tell_failed};
pub(crate) use super::outcome::{outcome, Outcome};
use crate::*;

/// How many of a conversation's messages may be sealed and waiting at once: the rest stay
/// typed until those are in. Bounds the outbox, and what a changed device list costs.
const SEALED_AT_ONCE: usize = 16;
/// Nothing more is sealed while the outbox holds this many envelopes (large ones count for
/// several: `History::outbox_load`).
const OUTBOX_FULL: usize = 384;
/// The longest a task waits before it asks the relay again.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long a recipient of whose devices the relay has no keys at all is asked for before the
/// messages to them fail. (A device without keys among others that have some holds up nothing: a
/// device being linked is in its account's roster before it has uploaded any. It is owed its
/// copies: `client_core::history::Owed`.)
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
    /// A sticker's id: its picture is looked for on this device as the message is recorded, not
    /// before (what is sent next must not get ahead). `body` is then its fallback.
    pub sticker: Option<String>,
    pub forwarded: bool,
}

/// Record a message as sent by the user. The caller lets go of the session and calls
/// [`Recorded::on_its_way`].
pub(crate) fn enqueue(s: &mut Session, draft: Draft) -> Result<Recorded, String> {
    let m = prepare(s, draft)?;
    s.history.queue_unsent(m.clone());
    Ok(Recorded {
        m,
        change: s.change_for_later(),
    })
}

/// A message that was recorded ([`enqueue`]).
#[must_use]
pub(crate) struct Recorded {
    pub(crate) m: Unsent,
    change: crate::saving::Change,
}

impl Recorded {
    /// Once it is in the vault it goes out by itself, whatever happens. Called without the
    /// session.
    pub(crate) async fn on_its_way(self, inner: &Arc<Mutex<Session>>) -> Result<Unsent, String> {
        let m = self.m;
        if let Err(e) = self.change.on_disk(inner).await {
            let mut s = inner.lock().await;
            // (Unless another write had it after all, or the conversation's task has taken it up
            // meanwhile: then that says.)
            let typed = |s: &Session| {
                let m = s.history.unsent_by_id(&m.msg_id);
                m.is_none_or(|m| m.sealed.is_none())
            };
            if !self.change.is_on_disk() && typed(&s) {
                s.history.cancel_unsent(&m.msg_id);
                return Err(e);
            }
        }
        kick(inner, &m.convo, m.group);
        Ok(m)
    }
}

/// `draft` as a message with an id of its own, not recorded yet.
pub(crate) fn prepare(s: &Session, draft: Draft) -> Result<Unsent, String> {
    if s.history.revoked() {
        return Err("this device was unlinked from the account — relink to continue".into());
    }
    let text = match &draft.attachment {
        None => Some(&draft.body),
        Some(a) => a.caption.as_ref(),
    };
    text.map_or(Ok(()), |t| cmd::checks::ensure_fits(t))?;
    let reply = draft
        .reply_to
        .as_deref()
        .and_then(|id| quote(s, &draft, id));
    let sticker = draft.sticker.as_deref();
    let sticker = sticker.map(|id| cmd::stickers::held(s, id)).transpose()?;
    Ok(Unsent {
        msg_id: client_core::callstate::random_call_id(),
        convo: draft.convo,
        username: draft.username,
        group: draft.group,
        body: draft.body,
        reply,
        attachment: draft.attachment,
        forwarded: draft.forwarded,
        sticker,
        picture: None,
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
        .map(|m| m.text())
        .or_else(|| s.history.unsent_by_id(id).map(Unsent::text))?;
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
    let (waiting, owed) = {
        let mut s = inner.lock().await;
        if s.account.is_none() {
            return;
        }
        (
            s.history.unsent_convos(),
            super::owed::look(&mut s, now_secs()),
        )
    };
    for (convo, group) in waiting.into_iter().chain(owed) {
        kick(inner, &convo, group);
    }
    cmd::changes::kick(inner);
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
    let mut keyless = Keyless::default();
    loop {
        task.begin();
        let over = tokio::select! {
            over = round(
                &task.inner,
                &task.key.1,
                task.group,
                keyless.long_enough(),
            ) => over,
            // Asked of a network that has gone: ask the one that is there now.
            () = network_back_for(Duration::from_secs(2)) => Round::More,
        };
        match over {
            Round::More => {
                tries = 0;
                keyless = Keyless::default();
                continue;
            }
            Round::Idle => {
                if task.end() {
                    return;
                }
                continue;
            }
            Round::Later(why) => {
                keyless.not_asked();
                if tries == 0 {
                    crate::diag!("[queue] a message waits: {why}");
                }
            }
            Round::Keyless => keyless.told(tokio::time::Instant::now()),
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

/// For how long the relay has been saying that it has no keys: the time between one time it said
/// so and the next. Time in which it could not be asked says nothing of the keys, and does not
/// count.
#[derive(Default)]
struct Keyless {
    so_far: Duration,
    last: Option<tokio::time::Instant>,
}

impl Keyless {
    fn told(&mut self, now: tokio::time::Instant) {
        // (No round is this far from the next: a machine that slept in between.)
        let since = self.last.replace(now).map(|last| now - last);
        self.so_far += since.unwrap_or_default().min(MAX_BACKOFF * 2);
    }

    fn not_asked(&mut self) {
        self.last = None;
    }

    fn long_enough(&self) -> bool {
        self.so_far >= KEYLESS_FOR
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
    /// The relay has no keys to open a session with for any device of a recipient's.
    Keyless,
}

/// One round for `convo`: seal what is typed, and look again at the devices of what was
/// sealed a while ago; and what a device was owed. With `give_up_keyless`, a recipient without
/// keys fails the message.
async fn round(
    inner: &Arc<Mutex<Session>>,
    convo: &str,
    group: bool,
    give_up_keyless: bool,
) -> Round {
    let (snap, recipients, username, multi, stale) = {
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
        let owed = s.owed.due.contains(convo);
        if !stale && !owed && (s.history.next_unsealed(convo).is_none() || full(&s, convo)) {
            return Round::Idle;
        }
        let (recipients, username) = match recipients(&s, convo, group) {
            Ok(to) => to,
            Err(why) => {
                super::owed::forget(&mut s, convo);
                fail(inner, &mut s, convo, group, &why);
                return Round::Idle;
            }
        };
        let Ok(snap) = Snapshot::take(&s) else {
            return Round::Idle;
        };
        (snap, recipients, username, s.multi_device, stale)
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
            // (What their devices are owed stays: the conversation goes on under the new key if
            // it is theirs and the user accepts it, and with it what is owed.)
            s.owed.due.remove(convo);
            fail(inner, &mut s, convo, group, &key_changed(&username));
            return Round::Idle;
        }
        // (Our own devices may be owed something also where no member is reached.)
        super::owed::pay(inner, &mut s, &snap, routes, convo, &username);
        let waits = stale || s.history.next_unsealed(convo).is_some();
        if waits && routes.reaches_nobody() {
            let why = "nobody in this group can be reached under the username it lists";
            fail(inner, &mut s, convo, group, why);
            return Round::Idle;
        }
        let keyless = s.account.as_ref().and_then(|a| {
            let unreachable = routes.unreachable(a);
            unreachable
                .first()
                .filter(|_| waits)
                .map(|name| why_keyless(name))
        });
        if let Some(why) = keyless {
            if !give_up_keyless {
                return Round::Keyless;
            }
            fail(inner, &mut s, convo, group, &why);
            return Round::Idle;
        }
    }
    let sealed = seal(&mut s, &snap, routes.as_ref(), convo, &username);
    let more = s.history.next_unsealed(convo).is_some() && !full(&s, convo);
    drop(s);
    if let Some(sealed) = sealed {
        // To its end, whatever becomes of this round.
        let inner = inner.clone();
        let saved = eng().spawn(async move {
            if save_sealed(&inner, &snap, sealed).await {
                spawn_outbox_drain(inner, snap.client, 0);
            }
        });
        let _ = saved.await;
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
    waiting >= SEALED_AT_ONCE || (waiting > 0 && s.history.outbox_load() >= OUTBOX_FULL)
}

/// What a round sealed ([`seal`]).
struct JustSealed {
    /// To be on the disk before any of it is posted.
    change: crate::saving::Change,
    /// The messages copies were sealed for.
    newly: Vec<String>,
    /// Those that were out by that.
    done: Vec<Settled>,
}

/// Put what was sealed on the disk, with the session let go of: true if that worked (there may
/// be something to post). Nothing sealed may be posted that a restart would not know about: its
/// keys would be used a second time. (A mailbox's task that finds it before waits as well.)
async fn save_sealed(inner: &Arc<Mutex<Session>>, snap: &Snapshot, sealed: JustSealed) -> bool {
    if let Err(e) = sealed.change.on_disk(inner).await {
        crate::diag!("[queue] the vault was not written: {e}");
        let mut s = inner.lock().await;
        if snap.holds(&s).is_ok() {
            for id in &sealed.newly {
                s.history
                    .fail_one_unsent(id, &format!("could not be saved: {e}"));
            }
            eng().emit("sync", ());
        }
        return false;
    }
    for one in sealed.done {
        settled(inner, one);
    }
    true
}

/// Seal, under the session lock, with no network: the devices of what is sealed already
/// compared with `routes`, then what is typed. `None` if there was nothing.
fn seal(
    s: &mut Session,
    snap: &Snapshot,
    routes: Option<&client_core::multidevice::FanRoutes>,
    convo: &str,
    username: &str,
) -> Option<JustSealed> {
    let now = now_secs();
    let sender = own_sender_key(s);
    s.open_stickers();
    let sess = &mut *s;
    let account = sess.account.as_mut()?;
    let history = &mut sess.history;
    let stickers = &sess.stickers;
    let mut done = Vec::new();
    // What was changed here before goes before what is new.
    let mut any =
        routes.is_some_and(|r| cmd::changes::complete(&snap.client, r, account, history, convo));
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
        let new = copies_for(snap, routes, account, history, stickers, &m, username);
        let (gone, copies) = match new {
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
            let edit = client_core::history::Change::edit(&m.msg_id, &words);
            let said = snap
                .client
                .say_change(account, history, &contact, edit, routes.is_some());
            if let Err(e) = said {
                crate::diag!("[queue] an edit could not be sealed: {e}");
            }
            if let Some(routes) = routes {
                cmd::changes::complete(&snap.client, routes, account, history, convo);
            }
        }
    }
    let sealed_before = newly.len();
    while history.sealed_waiting(convo) < SEALED_AT_ONCE {
        let Some(m) = history.next_unsealed(convo).cloned() else {
            break;
        };
        if newly.len() > sealed_before && history.outbox_load() >= OUTBOX_FULL {
            break;
        }
        any = true;
        match copies_for(snap, routes, account, history, stickers, &m, username) {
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
    any.then(|| JustSealed {
        change: s.change(),
        newly,
        done,
    })
}

/// Copies of `m` for the devices it has none for yet: those in `routes`, or, with none, the
/// contact's one mailbox (a relay that does not know of devices).
fn copies_for(
    snap: &Snapshot,
    routes: Option<&client_core::multidevice::FanRoutes>,
    account: &mut Account,
    history: &mut History,
    stickers: &crate::stickers::Stickers,
    m: &Unsent,
    username: &str,
) -> client_core::Result<client_core::multidevice::SealedUnsent> {
    let m = &*stickers.with_picture(m);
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
    tell_failed(
        history,
        &m.convo,
        m.group,
        std::slice::from_ref(&m.msg_id),
        why,
    );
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

/// Whose devices a message to `convo` goes to — and for a contact its username — or why it
/// cannot go there.
fn recipients(s: &Session, convo: &str, group: bool) -> Result<(To, String), String> {
    if s.history.revoked() {
        return Err("this device was unlinked from the account — relink to continue".into());
    }
    if group {
        let g = s
            .history
            .group(convo)
            .ok_or("this group is no longer here")?;
        cmd::groups::ensure_in_group(g)?;
        let to = To::Group {
            id: convo.to_string(),
            members: s.history.members_listed(convo),
        };
        return Ok((to, String::new()));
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
    Ok((To::Contact(username.clone()), username))
}

/// Are `recipients` still whom `convo` goes to? `Err(None)`: others now; `Err(Some(why))`:
/// nobody.
fn recipients_unchanged(
    s: &Session,
    convo: &str,
    group: bool,
    was: &To,
) -> Result<(), Option<String>> {
    match recipients(s, convo, group) {
        Ok((now, _)) if now == *was => Ok(()),
        Ok(_) => Err(None),
        Err(why) => Err(Some(why)),
    }
}

/// The relay hands out no keys for any of `name`'s devices, so nothing can be sealed for them.
fn why_keyless(name: &str) -> String {
    format!(
        "the relay has no keys for {name}'s device — send it again once they have opened Sona there"
    )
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
        tell_failed(&s.history, convo, group, &failed, why);
    }
    eng().emit("sync", ());
    changed().notify_waiters();
    // What waited behind its copies for the same devices.
    if let Some(client) = s.client.clone() {
        spawn_outbox_drain(inner.clone(), client, 0);
    }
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
            emit_failed(&m.convo, m.group, m.in_doubt(), &why);
            eng().emit("sync", ());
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
#[path = "queue_calls_tests.rs"]
mod queue_calls_tests;
#[cfg(test)]
#[path = "queue_devices_tests.rs"]
mod queue_devices_tests;
#[cfg(test)]
#[path = "queue_members_tests.rs"]
mod queue_members_tests;
#[cfg(test)]
#[path = "queue_stickers_tests.rs"]
mod queue_stickers_tests;
#[cfg(test)]
#[path = "queue_tests.rs"]
pub(crate) mod queue_tests;
#[cfg(test)]
#[path = "queue_writes_tests.rs"]
mod queue_writes_tests;
