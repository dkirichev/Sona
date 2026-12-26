//! What the user does to a group, and telling the group of it.
//!
//! [`change`] is the one way a command does something to a group that others are to hear of: it is
//! done here and put down for them (`client_core::history::GroupNews`) in one write, and only then
//! does anything go out. The command does not wait for the network, and works without one. If the
//! write fails nothing was done, here or anywhere.
//!
//! The group's own task ([`super::queue`]) then tells the others, in the order things were done:
//! each of its rounds begins with [`round`], which asks the relay for everybody's devices with the
//! session released and seals what is put down for all of them. Messages written after a change
//! are sealed after it. A device without keys is told when it has some ([`super::owed`]).
//!
//! **What others did meanwhile counts.** A list of the group's members, and its name, timer, picture
//! and pins, are not told before everything has been read that waited at the relay ([`unread`]):
//! somebody may have left, or changed the same. Then what is told is brought up to date first
//! ([`up_to_date`]), in the hold that seals it. With the relay's connection there that is no wait at
//! all; without it the group waits as it does without a network.

use std::time::Duration;

use client_core::history::{GroupNews, Listed};
use client_core::Reuse;
use tokio::sync::MutexGuard;
use tokio::time::Instant;

use super::off_lock::{fan_routes_to, knows_devices, Halt, Snapshot, To};
use crate::delivery_link::{all_is_read, caught_up, read_since};
use crate::*;

/// Do something to the group `group_id` and tell it: `doing` changes the history and puts down
/// who is to hear of what (`History::tell_group`, [`super::group_epoch::hand_on`]).
pub(crate) async fn change(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    doing: impl FnOnce(&mut Session) -> Result<(), String>,
) -> Result<(), String> {
    {
        let mut s = inner.lock().await;
        if s.client.is_none() {
            return Err("not configured".into());
        }
        if s.account.is_none() {
            return Err("locked".into());
        }
        let before = s.history.clone();
        if let Err(e) = doing(&mut s).and_then(|()| s.persist()) {
            s.history = before;
            return Err(e);
        }
        crate::call::outcall::follow(inner, &mut s);
    }
    cmd::queue::kick(inner, group_id, true);
    Ok(())
}

/// The group is here, and we are in it: what [`change`] is for.
pub(crate) fn ours<'a>(
    s: &'a Session,
    group_id: &str,
) -> Result<&'a client_core::GroupRecord, String> {
    let g = s.history.group(group_id).ok_or("no such group")?;
    cmd::groups::ensure_in_group(g)?;
    Ok(g)
}

/// Everybody in `group_id` is to hear of `news`.
pub(crate) fn tell(s: &mut Session, group_id: &str, news: GroupNews) {
    s.history.tell_group(group_id, news, now_secs());
}

/// How telling a group went.
pub(super) enum Step {
    /// Everybody who can be told is: what else there is to send comes next.
    Told,
    /// The outbox is full. Goes on when some of it is in.
    NoRoom,
    /// The relay could not be asked.
    Later(String),
    /// The session it ran in is over.
    Over,
}

/// Tell `group_id` what is put down for it, if anything is.
pub(super) async fn round(inner: &Arc<Mutex<Session>>, group_id: &str) -> Step {
    // (Again if something was done while the relay was asked: it may be for others.)
    for _ in 0..8 {
        let began = Instant::now();
        let (snap, members) = {
            let mut s = inner.lock().await;
            let Ok(snap) = Snapshot::take(&s) else {
                return Step::Over;
            };
            match whom(&mut s, group_id) {
                // (Asked how far that is while the devices are looked up.)
                Some(_) if unread(&s, group_id, began) && caught_up(&s).is_none() => {
                    return Step::Later(UNREAD.into());
                }
                Some(members) => (snap, members),
                None => return Step::Told,
            }
        };
        match knows_devices(inner, &snap).await {
            Some(true) => {}
            Some(false) => return round_single(inner, &snap, group_id, began).await,
            None => {
                let why = "the relay's capabilities are not known yet";
                return no_answer(inner, &snap, group_id, why.into()).await;
            }
        }
        let to = To::Group {
            id: group_id.to_string(),
            members,
        };
        let (routes, mut s) = match fan_routes_to(inner, &snap, &to, Reuse::IfUnchanged).await {
            Ok(there) => there,
            Err(Halt::Over(_)) => return Step::Over,
            Err(Halt::Later(why)) => return no_answer(inner, &snap, group_id, why).await,
            Err(Halt::Never(why)) => {
                stuck(inner, &snap, group_id, &why).await;
                return Step::Told; // what else there is to send meets the same, and says so
            }
        };
        // (That took long: the network may have been away since the relay was asked.)
        let until = match began.elapsed() > SLOW {
            true => Instant::now(),
            false => began,
        };
        if unread(&s, group_id, until) {
            drop(s);
            s = match read_soon(inner, &snap, group_id, until).await {
                Ok(s) => s,
                Err(step) => return step,
            };
        }
        up_to_date(&mut s, group_id);
        // What a device is owed of the group from before comes first.
        super::owed::pay(inner, &mut s, &snap, &routes, group_id, "");
        let sess = &mut *s;
        let Some(account) = sess.account.as_mut() else {
            return Step::Over;
        };
        let room = client_core::history::OUTBOX_FULL;
        let history = &mut sess.history;
        let told = match snap
            .client
            .tell_group(&routes, account, history, group_id, room)
        {
            Ok(told) => told,
            Err(e) => {
                crate::diag!("[groups] a change could not be sealed: {e}");
                return Step::Later(e.to_string());
            }
        };
        if told.changed {
            if told.failed.is_none() {
                sess.owed.stuck.remove(group_id);
            }
            save_and_post(inner, &snap, s.change());
        }
        drop(s);
        if told.too_long {
            crate::diag!("[groups] a change is too long to be told");
            let why = client_core::ClientError::TooLong.to_string();
            say_untold(inner, group_id, &why, true).await;
        }
        if let Some(why) = told.failed {
            stuck(inner, &snap, group_id, &why).await;
        }
        if told.no_room {
            return Step::NoRoom;
        }
        if !told.changed && !told.ask_again {
            return Step::Told; // what is left waits for its turn at a device
        }
    }
    Step::Later("the group keeps changing".into())
}

const UNREAD: &str = "what waited at the relay is not read yet";

/// Looking up a group's devices takes less than this, with a network that is there.
const SLOW: Duration = Duration::from_secs(1);

/// Is there something to tell `group_id` that depends on what others did meanwhile, and may the
/// relay still have some of that for us, from before `until`? (After an outage of seconds, in which
/// no request had to be given up, it may come later than the answer to a request.)
fn unread(s: &Session, group_id: &str, until: Instant) -> bool {
    s.history.group_waits_to_read(group_id) && !(read_since(s, until) && all_is_read(s))
}

/// The delivery socket may be dead if an answer takes longer than this, …
const DOUBTFUL: Duration = Duration::from_secs(10);

/// … and by this one that is opened in its place should be there.
const ANSWER: Duration = Duration::from_secs(30);

/// The session, once that is read. That takes as long as an answer of the relay does, and on a slow
/// line that is seconds. (The next round would want a newer one: to give up sooner is to never get
/// there.) A socket that does not answer has to prove itself, or another one is opened: what
/// waited at the relay until then comes first there.
async fn read_soon<'a>(
    inner: &'a Arc<Mutex<Session>>,
    snap: &Snapshot,
    group_id: &str,
    until: Instant,
) -> Result<MutexGuard<'a, Session>, Step> {
    let since = Instant::now();
    let mut doubted = false;
    while since.elapsed() < ANSWER {
        let s = inner.lock().await;
        if snap.holds(&s).is_err() {
            return Err(Step::Over);
        }
        if !unread(&s, group_id, until) {
            return Ok(s);
        }
        if since.elapsed() > DOUBTFUL && !std::mem::replace(&mut doubted, true) {
            snap.client.doubt();
        }
        drop(s);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(Step::Later(UNREAD.into()))
}

/// The relay could not be asked for `group_id`. The network may be gone, and the delivery socket not
/// know that yet: when the relay answers again, what others did until then may still be on its way.
async fn no_answer(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    group_id: &str,
    why: String,
) -> Step {
    let s = inner.lock().await;
    if s.history.group_waits_to_read(group_id) && all_is_read(&s) {
        snap.client.doubt();
    }
    Step::Later(why)
}

/// What `group_id` is about to be told goes by who is in it now, by all that was read.
fn up_to_date(s: &mut Session, group_id: &str) {
    if !s.history.group_waits_to_read(group_id) {
        return;
    }
    // (Somebody may have left on a device that is known to be theirs only since just now.)
    let released = s.history.release_known(group_id, now_secs());
    crate::group_look::show(s, &released);
    super::group_members::without_who_left(s, group_id);
}

/// Whom what is put down for `group_id` is for, and whoever is in it now (what they are owed of it
/// goes along); `None` if nothing is to be done. What waits only for a device without keys is
/// taken up when it is time to look for that ([`super::owed`]), or there is a session with it.
fn whom(s: &mut Session, group_id: &str) -> Option<Vec<Listed>> {
    let account = s.account.as_ref()?;
    let mut waits = s.history.group_changes_need(group_id);
    let due =
        s.owed.due.contains(group_id) || waits.any(|key| account.ratchet_ref().has_session(key));
    let mut whom = s.history.group_changes_for(group_id, due)?;
    if s.history.group(group_id).is_some_and(|g| !g.left) {
        for m in s.history.members_listed(group_id) {
            let is = |w: &Listed| w.member.identity_key == m.member.identity_key;
            if !whom.iter().any(is) {
                whom.push(m);
            }
        }
    }
    Some(whom)
}

/// Put what was sealed on the disk, and post it after that, whatever becomes of who asked. (A
/// mailbox's task that finds it before waits for the same write; if that fails, nothing is posted
/// until one works.)
fn save_and_post(inner: &Arc<Mutex<Session>>, snap: &Snapshot, sealed: crate::saving::Change) {
    let (inner, client) = (inner.clone(), snap.client.clone());
    eng().spawn(async move {
        if let Err(e) = sealed.on_disk(&inner).await {
            crate::diag!("[groups] the vault was not written: {e}");
        }
        drain_outbox(&inner, &client).await;
    });
}

/// On a relay that does not know of devices: one copy for each member. The account is held while
/// a session with somebody new is opened, as everything is there.
async fn round_single(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    group_id: &str,
    began: Instant,
) -> Step {
    let mut s = match read_soon(inner, snap, group_id, began).await {
        Ok(s) => s,
        Err(step) => return step,
    };
    up_to_date(&mut s, group_id);
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return Step::Over;
    };
    let history = &mut sess.history;
    let told = snap.client.tell_group_single(account, history, group_id);
    let told = told.await;
    save_and_post(inner, snap, s.change());
    drop(s);
    match told {
        Ok(_) => Step::Told,
        Err(e) => no_answer(inner, snap, group_id, e.to_string()).await,
    }
}

/// What was done to `group_id` cannot be told for a reason that waiting does not cure by itself:
/// the page is told, once. It stays put down: who is in a group must not differ for good between
/// this device and everybody else, and the next unlock, or sign of the network, tries again.
async fn stuck(inner: &Arc<Mutex<Session>>, snap: &Snapshot, group_id: &str, why: &str) {
    let mut s = inner.lock().await;
    if snap.holds(&s).is_err() || !s.owed.stuck.insert(group_id.to_string()) {
        return;
    }
    crate::diag!("[groups] a change cannot be told: {why}");
    drop(s);
    say_untold(inner, group_id, why, false).await;
}

/// The page is to say that something done to `group_id` has not reached the others, or, with
/// `never`, that it will not.
async fn say_untold(inner: &Arc<Mutex<Session>>, group_id: &str, why: &str, never: bool) {
    let s = inner.lock().await;
    let name = s.history.group(group_id).map(|g| g.name.clone());
    eng().emit(
        "change_failed",
        serde_json::json!({
            "convo": group_id,
            "group": name.unwrap_or_default(),
            "why": why,
            "never": never,
        }),
    );
}

#[cfg(test)]
#[path = "group_news_tests.rs"]
mod tests;
