//! Edits and deletions of 1:1 messages, told to every device that has the message
//! (`client_core::history` `changes`).
//!
//! [`say`] is part of the command that makes the change: sealed for every device known here and
//! written with it, so it goes out like a message does, whatever becomes of the network, the
//! vault or the process. Which other devices there are is asked of the relay afterwards, by one
//! task for the session ([`kick`]), with the session lock released; it keeps asking until it
//! has had an answer for every change.

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::history::{Change, PendingChange};
use client_core::multidevice::FanRoutes;
use client_core::Reuse;
use tokio::time::Instant;

use super::off_lock::{fan_routes_to, Halt, Snapshot, To};
use crate::*;

/// The longest the task waits before it asks the relay again.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long a device whose keys the relay does not hand out is asked for all the time. After that
/// the change is set aside for it, and it is looked for when a device that is owed a message is
/// ([`super::owed`]).
const KEYLESS_FOR: Duration = Duration::from_secs(240);

/// This device's identity key: who made an edit here ([`client_core::history::EditedAt`]).
pub(crate) fn this_device(s: &Session) -> String {
    let account = s.account.as_ref();
    account.map_or_else(String::new, |a| a.ratchet_ref().identity_key())
}

/// Tell everyone of `change`, made here to the conversation with `peer`. The caller applies it
/// to the history, writes both, lets go of the session and calls [`kick`].
pub(crate) fn say(
    s: &mut Session,
    username: &str,
    peer: &str,
    change: Change,
) -> Result<(), String> {
    let client = s.client.clone().ok_or("not configured")?;
    // On a relay known not to know of devices there is nobody else to ask for. Nor for the end of
    // a whole conversation with someone who is blocked: the block goes with the contact.
    let blocked = s.history.peer_blocked(peer);
    let ends_blocked = change.msg_id.is_none() && blocked;
    let complete = (s.multi_device || s.prefs.relay_multi_device.is_none()) && !ends_blocked;
    let account = s.account.as_mut().ok_or("locked")?;
    let contact = contact_for(username, peer);
    let told = client
        .say_change(account, &mut s.history, &contact, change, complete)
        .map_err(|e| e.to_string())?;
    if told == 0 && !complete && !blocked {
        return Err(format!("no secure session with {username} yet"));
    }
    Ok(())
}

/// The changes made in `convo` go to the devices in `routes` that are without them: before
/// anything is sealed for those that is newer. True if that changed anything: the caller writes
/// the vault.
pub(crate) fn complete(
    client: &Client,
    routes: &FanRoutes,
    account: &mut Account,
    history: &mut History,
    convo: &str,
) -> bool {
    let pending: Vec<PendingChange> = history
        .pending_changes()
        .iter()
        .filter(|c| c.convo == convo && routes.primary_key(&c.username).is_some())
        .cloned()
        .collect();
    for c in &pending {
        if let Err(e) = client.complete_change(routes, account, history, c) {
            crate::diag!("[changes] one could not be sealed: {e}");
        }
    }
    pending
        .iter()
        .any(|c| !history.pending_changes().contains(c))
}

struct Task {
    /// A change was made since the round that is running started.
    again: bool,
    wake: Arc<tokio::sync::Notify>,
}

/// One task for each session (several live in one process in the tests).
fn tasks() -> std::sync::MutexGuard<'static, HashMap<usize, Task>> {
    static TASKS: std::sync::OnceLock<StdMutex<HashMap<usize, Task>>> = std::sync::OnceLock::new();
    TASKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// See to the devices the changes on record have not gone to: start the task, or tell the one
/// running.
pub(crate) fn kick(inner: &Arc<Mutex<Session>>) {
    let key = Arc::as_ptr(inner) as usize;
    let wake = Arc::new(tokio::sync::Notify::new());
    {
        let mut tasks = tasks();
        if let Some(task) = tasks.get_mut(&key) {
            task.again = true;
            task.wake.notify_one();
            return;
        }
        let task = Task {
            again: false,
            wake: wake.clone(),
        };
        tasks.insert(key, task);
    }
    let task = Running {
        key,
        inner: inner.clone(),
    };
    eng().spawn(async move { run(task, wake).await });
}

/// The running task: off the list however it ends.
struct Running {
    key: usize,
    inner: Arc<Mutex<Session>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // (`end` has let go of the name otherwise, and a new task may hold it.)
        if std::thread::panicking() {
            tasks().remove(&self.key);
        }
    }
}

impl Running {
    /// Nothing left to do: over, unless a change was made since the round began.
    fn end(&self) -> bool {
        let mut tasks = tasks();
        if tasks.get(&self.key).is_some_and(|t| t.again) {
            return false;
        }
        tasks.remove(&self.key);
        true
    }
}

async fn run(task: Running, wake: Arc<tokio::sync::Notify>) {
    let mut tries = 0u32;
    // Since when a change waits only for keys.
    let mut keyless: HashMap<String, Instant> = HashMap::new();
    loop {
        if let Some(t) = tasks().get_mut(&task.key) {
            t.again = false;
        }
        if round(&task.inner, &mut keyless).await {
            if task.end() {
                return;
            }
            tries = 0;
            continue;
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

/// Ask for the devices of everyone a change is on record for, and seal it for those without.
/// True: there is nothing more to do (or no session to do it in — the next unlock starts again).
async fn round(inner: &Arc<Mutex<Session>>, keyless: &mut HashMap<String, Instant>) -> bool {
    let (snap, names, aside) = {
        let mut s = inner.lock().await;
        let Ok(snap) = Snapshot::take(&s) else {
            return true;
        };
        let mut names: Vec<String> = Vec::new();
        let aside = std::mem::take(&mut s.owed.changes);
        for c in s.history.pending_changes() {
            let now = c.aside.is_none() || (aside && !s.history.peer_blocked(&c.convo));
            if now && !names.contains(&c.username) {
                names.push(c.username.clone());
            }
        }
        if names.is_empty() {
            return true;
        }
        if !s.multi_device {
            if s.prefs.relay_multi_device.is_none() {
                return false; // the relay has not said yet whether it knows of devices
            }
            give_up(&mut s, |_| true, "this relay does not know of devices");
            return true;
        }
        (snap, names, aside)
    };
    let mut done = true;
    for name in names {
        let to = To::Contact(name.clone());
        let answer = fan_routes_to(inner, &snap, &to, Reuse::IfUnchanged).await;
        let (routes, mut s) = match answer {
            Ok(answer) => answer,
            Err(Halt::Over(_)) => return true,
            Err(Halt::Later(_)) => {
                inner.lock().await.owed.changes |= aside;
                done = false;
                continue;
            }
            Err(Halt::Never(why)) => {
                let mut s = inner.lock().await;
                if snap.holds(&s).is_ok() {
                    give_up(&mut s, |c| c.username == name, &why);
                }
                continue;
            }
        };
        let sess = &mut *s;
        let Some(account) = sess.account.as_mut() else {
            return true;
        };
        let convos: std::collections::HashSet<String> = sess
            .history
            .pending_changes()
            .iter()
            .filter(|c| c.username == name)
            .map(|c| c.convo.clone())
            .collect();
        for convo in convos {
            complete(&snap.client, &routes, account, &mut sess.history, &convo);
        }
        // What is left waits for the keys of a device — or, if it has some, for what is queued
        // for it to be in.
        let account = sess.account.as_ref().map(Account::ratchet_ref);
        let keys = |key: &str| account.is_some_and(|a| a.has_session(key));
        let left = sess.history.pending_changes().iter();
        let left = left.filter(|c| c.username == name && c.aside.is_none());
        let left: Vec<(String, bool, bool)> = left
            .map(|c| {
                let blocked = sess.history.peer_blocked(&c.convo);
                let only_waits = c.without.iter().all(|(_, key)| keys(key));
                (c.id.clone(), blocked, only_waits)
            })
            .collect();
        for (id, blocked, only_waits) in left {
            if blocked {
                // For when they are not. (The user was told.)
                sess.history.set_change_aside(&id, now_secs());
                continue;
            }
            if only_waits {
                done = false;
                continue;
            }
            let since = *keyless.entry(id.clone()).or_insert_with(Instant::now);
            if since.elapsed() >= KEYLESS_FOR {
                set_aside(sess, &id);
            } else {
                done = false;
            }
        }
        // Nothing sealed is posted that a restart would not know about.
        if let Err(e) = sess.persist() {
            crate::diag!("[changes] the vault was not written: {e}");
            done = false;
            continue;
        }
        drop(s);
        spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
    }
    done
}

/// The change `id` has gone to everybody but devices without keys: it is told them when they
/// have some.
fn set_aside(s: &mut Session, id: &str) {
    s.history.set_change_aside(id, now_secs());
    let all = s.history.pending_changes().iter();
    let it: Vec<PendingChange> = all.filter(|c| c.id == id).cloned().collect();
    say_if_nobody_was_told(s, &it, "a device has no keys at the relay");
}

/// `which` changes go to nobody else: those who were told them have them.
fn give_up(s: &mut Session, which: impl Fn(&PendingChange) -> bool, why: &str) {
    let over: Vec<PendingChange> = s
        .history
        .pending_changes()
        .iter()
        .filter(|c| which(c))
        .cloned()
        .collect();
    for c in &over {
        s.history.change_done(&c.id);
    }
    if over.is_empty() {
        return;
    }
    crate::diag!(
        "[changes] {} went only to the devices known: {why}",
        over.len()
    );
    let _ = s.persist();
    say_if_nobody_was_told(s, &over, why);
}

/// None of their devices was told of one of `changes`: the user believes otherwise.
fn say_if_nobody_was_told(s: &Session, changes: &[PendingChange], why: &str) {
    let told = |c: &&PendingChange| {
        let theirs = |key: &String| s.history.attribute_device(key) == c.convo;
        c.sealed_for.iter().any(|(_, key)| theirs(key))
    };
    if let Some(c) = changes.iter().find(|c| !told(c)) {
        say_untold(&c.convo, &c.change, why);
    }
}

/// A change made here has not reached the other side: `why`.
pub(crate) fn say_untold(convo: &str, change: &Change, why: &str) {
    let what = match change.body {
        Some(_) => "edit",
        None => "deletion",
    };
    eng().emit(
        "change_failed",
        serde_json::json!({ "convo": convo, "what": what, "why": why }),
    );
}

#[cfg(test)]
#[path = "changes_tests.rs"]
pub(super) mod changes_tests;
