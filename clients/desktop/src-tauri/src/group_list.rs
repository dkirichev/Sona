//! A group's list kept right without anybody being asked to.
//!
//! What a member goes by can change after the group's list was signed, and so can the device that
//! signs it (`client_core`'s `history::known_names` and `history::renewal` say when). Here is what
//! needs the relay: key transparency confirms what a new list would say, then this device signs it,
//! if the group's key is on this device, and hands it on (`cmd::group_epoch`). One list for all
//! that changed, one task in a session, and nothing while the relay cannot be asked: it is tried
//! again when the network is back.
//!
//! Also asked here: whether a member whose key a new list replaced handed it on themselves, so
//! that what they sent before stays theirs.

use std::time::Duration;

use client_core::history::{AdminKey, NewList};
use client_core::multidevice::Confirmed;
use client_core::GroupMember;

use crate::delivery_link::{all_is_read, read_since};
use crate::*;

/// Changes that come together go into one list.
const GATHER: Duration = Duration::from_secs(2);
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(300);
/// An answer of the relay's takes less than this, or the socket has to prove itself.
const READ_WITHIN: Duration = Duration::from_secs(10);

/// The groups of the calls this device is in, rings for or could join: a call knows its members
/// by the names they have as it begins.
pub(crate) fn in_a_call(s: &Session) -> Vec<String> {
    let mut groups: Vec<String> = [
        s.group_call.as_ref().map(|c| &c.group_id),
        s.group_starting.as_ref().map(|c| &c.group_id),
        s.group_incoming.as_ref().map(|o| &o.group_id),
        s.group_claiming.as_ref().map(|c| &c.offer.group_id),
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect();
    groups.extend(crate::call::group_seen::groups_running(s));
    // Between two calls of it that began at once.
    groups.extend(s.crossing.waits_for().map(|(group, _)| group.to_string()));
    groups.sort();
    groups.dedup();
    groups
}

/// The names shown in a group stay as they are while a call of it runs here, and become what they
/// are now once it is over.
pub(crate) fn follow_calls(s: &mut Session) {
    let groups = in_a_call(s);
    let groups: Vec<&str> = groups.iter().map(String::as_str).collect();
    if s.history.hold_names(&groups) {
        let _ = s.persist();
        eng().emit("sync", ());
    }
}

/// This device's keys, and our username.
fn ours(s: &Session) -> Option<(String, String, String)> {
    let account = s.account.as_ref()?;
    let ratchet = account.ratchet_ref();
    let username = account.account_id().to_string();
    Some((ratchet.identity_key(), ratchet.signing_key(), username))
}

/// Where the key is that signs the next list of `group_id`.
pub(crate) fn admin_key(s: &Session, group_id: &str) -> AdminKey {
    match ours(s) {
        Some((key, signer, me)) => s.history.admin_key(group_id, &key, &signer, &me),
        None => AdminKey::Elsewhere,
    }
}

/// Gate an admin-only action: the key that signs a change of the group's members is on this
/// device. Else why not.
pub(crate) fn require_admin(s: &Session, group_id: &str) -> Result<(), String> {
    match admin_key(s, group_id) {
        AdminKey::Here => Ok(()),
        _ => Err(admin_note(s, group_id)
            .unwrap_or_else(|| "only the group admin can do that".to_string())),
    }
}

/// Why this device cannot change the group's members although our account is their admin.
pub(crate) fn admin_note(s: &Session, group_id: &str) -> Option<String> {
    let words = match admin_key(s, group_id) {
        AdminKey::Here | AdminKey::Elsewhere => return None,
        AdminKey::OnPrimary => {
            "You are this group's admin. Members are added and removed on your primary device."
        }
        AdminKey::OnLinked => {
            "You are this group's admin, but it was made on another device of yours, and its \
             members are changed there. If you unlink that device, nobody can change them any more."
        }
        AdminKey::OnEarlier => {
            "You are this group's admin, but the right to change its members is still with the \
             device that was your primary before. Open Sona there, up to date and online, and it \
             is handed over. If you unlink that device first, nobody can change the members any \
             more."
        }
        AdminKey::Gone => {
            "Nobody can change this group's members any more: that right stayed with a device of \
             yours that is no longer linked. Messages and calls go on as before. To change who is \
             in it, start a new group."
        }
    };
    Some(words.to_string())
}

/// The member of `g` that the page means: the one with the key `key`, else who goes by
/// `username`.
pub(crate) fn member(
    g: &client_core::GroupRecord,
    username: &str,
    key: Option<&str>,
) -> Result<GroupMember, String> {
    let is = |m: &&GroupMember| match key {
        Some(key) => m.identity_key == key,
        None => m.username == username.trim(),
    };
    let found = g.members.iter().find(is).cloned();
    found.ok_or_else(|| "not a member of this group".into())
}

fn questions(s: &Session) -> Vec<client_core::history::KeyChange> {
    ours(s).map_or(Vec::new(), |(.., me)| s.history.replaced_members(&me))
}

/// The lists to sign. None before everything is read that had waited at the relay: somebody may
/// have left meanwhile, and a list that still has them would bring them back.
fn lists(s: &Session) -> Vec<NewList> {
    if crate::delivery_link::caught_up(s).is_none() {
        return Vec::new();
    }
    ours(s).map_or(Vec::new(), |(key, signer, me)| {
        s.history.lists_to_sign(&key, &signer, &me)
    })
}

/// The session, once everything is read that was at the relay at `until`, over a socket nothing
/// speaks against: a leave that is still on its way there would be undone by the list. `None`: not
/// within [`READ_WITHIN`], or the session is over.
async fn read_up<'a>(
    inner: &'a Arc<Mutex<Session>>,
    client: &Arc<Client>,
    unlock: u64,
    until: tokio::time::Instant,
) -> Option<tokio::sync::MutexGuard<'a, Session>> {
    let began = tokio::time::Instant::now();
    loop {
        let s = inner.lock().await;
        if !holds(&s, client, unlock) {
            return None;
        }
        if read_since(&s, until) && all_is_read(&s) {
            return Some(s);
        }
        drop(s);
        if began.elapsed() > READ_WITHIN {
            client.doubt();
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Start, if there is something to sign or to ask and nobody is at it.
pub(crate) fn kick(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session) {
    follow_calls(s);
    if s.account.is_none()
        || s.group_list == Some(s.unlock_seq)
        || s.history.revoked()
        || !is_current(s, client)
        || (questions(s).is_empty() && lists(s).is_empty())
    {
        return;
    }
    s.group_list = Some(s.unlock_seq);
    let (inner, client, unlock) = (inner.clone(), client.clone(), s.unlock_seq);
    eng().spawn(async move { run(&inner, &client, unlock).await });
}

/// Is the session still the one this was started in, over the same relay and route?
fn holds(s: &Session, client: &Arc<Client>, unlock: u64) -> bool {
    s.account.is_some() && s.unlock_seq == unlock && is_current(s, client) && !client.is_retired()
}

async fn run(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, unlock: u64) {
    let mut pause = FIRST_PAUSE;
    tokio::time::sleep(GATHER).await;
    loop {
        let (questions, lists) = {
            let mut s = inner.lock().await;
            // Another unlock has a task of its own.
            if s.group_list != Some(unlock) {
                return;
            }
            let here = holds(&s, client, unlock) && !s.history.revoked();
            follow_calls(&mut s);
            let work = here.then(|| (questions(&s), lists(&s)));
            match work.filter(|(questions, lists)| !questions.is_empty() || !lists.is_empty()) {
                Some(work) => work,
                None => {
                    s.group_list = None;
                    return;
                }
            }
        };
        let mut later = false;
        for change in &questions {
            let answer = client.handed_on(change, true).await;
            let mut s = inner.lock().await;
            if !holds(&s, client, unlock) {
                break;
            }
            match answer {
                Ok(true) => s.history.note_handed_on(&change.from, &change.to),
                Ok(false) => s.history.note_replacement_unproven(change),
                Err(_) => {
                    later = true;
                    continue;
                }
            }
            let _ = s.persist();
            eng().emit("sync", ());
        }
        for list in &lists {
            later |= !renew(inner, client, unlock, list).await;
        }
        if later {
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = eng().network_back() => {}
            }
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }
}

/// What key transparency said of `list` goes into the history. `Ok`: it is to be signed, over to
/// the signing key of our account's new primary device if it hands the group to that. `Err`: not
/// as it is; `true` if there is another one to look at now (or none), `false` if what was said
/// changed nothing of what is due: then it is asked again later, and not at once.
pub(crate) fn taken_in(
    s: &mut Session,
    list: &NewList,
    answer: client_core::Result<Confirmed>,
) -> Result<Option<String>, bool> {
    match answer {
        Ok(Confirmed::Yes { new_admin }) => return Ok(new_admin),
        Ok(Confirmed::No(names)) => {
            for (name, now) in &names {
                s.history.note_name_given_up(name, now.as_deref());
            }
        }
        Ok(Confirmed::Moved(moved)) => {
            for (change, now) in &moved {
                s.history.note_handed_on(&change.from, &change.to);
                s.history.remember_name(&change.username, now);
            }
        }
        Ok(Confirmed::NeverPrimary) => s.history.note_never_primary(),
        Ok(Confirmed::NotOurs) | Err(_) => return Err(false),
    }
    let _ = s.persist();
    Err(no_longer(s, list))
}

/// `list` is not one of those to sign any more.
fn no_longer(s: &Session, list: &NewList) -> bool {
    lists(s).iter().all(|now| now != list)
}

/// Have `list` confirmed, sign it and hand it on. `false`: it is to be tried again later.
async fn renew(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    unlock: u64,
    list: &NewList,
) -> bool {
    let my_key = {
        let s = inner.lock().await;
        match ours(&s) {
            // (What was said of a list before this one may have settled it too.)
            Some((key, ..)) if !no_longer(&s, list) => key,
            _ => return true,
        }
    };
    let asked = tokio::time::Instant::now();
    let answer = client.confirm_list(list, &my_key).await;
    let Some(mut s) = read_up(inner, client, unlock, asked).await else {
        return false; // (or the session is over, and the next look sees that)
    };
    let new_admin = match taken_in(&mut s, list, answer) {
        Ok(new_admin) => new_admin,
        Err(another) => return another,
    };
    drop(s);
    // Signed from what the group is now, in the hold that puts it down (`group_news::change`): two
    // things done at once never sign the same number. Nothing is written if it is not as it was.
    let mut signed = false; // or about to be
    let done = cmd::group_news::change(inner, &list.group_id, |s| {
        follow_calls(s);
        if !holds(s, client, unlock) || no_longer(s, list) {
            return Err("another list by now".into());
        }
        signed = true;
        let admin = s.history.group_admin(&list.group_id);
        let admin = admin.ok_or("group has no admin")?;
        let account = s.account.as_ref().ok_or("locked")?;
        let epoch = client.sign_list(account, admin, list, new_admin.as_deref());
        let epoch = epoch.map_err(|e| e.to_string())?;
        crate::diag!(
            "[group] {}: signed list {} ({} name(s) changed, {} left{})",
            list.group_id.chars().take(8).collect::<String>(),
            epoch.seq,
            list.changed.len(),
            list.without.len(),
            if list.hands_over.is_some() {
                ", handed over to our primary device"
            } else {
                ""
            }
        );
        // No line in the thread: nobody came or went.
        cmd::group_epoch::hand_on(s, &epoch, None)
    })
    .await;
    match done {
        Ok(()) => {
            eng().emit("sync", ());
            true
        }
        Err(e) if signed => {
            crate::diag!("[group] a list of ours was not put down: {e}");
            false
        }
        Err(_) => true, // looked at from the start
    }
}

/// At an unlock: a group whose list still has us under a username we gave up is renewed by its
/// admin's device, once that knows what we go by. It is told again, once a day at most.
pub(crate) async fn tell_admins(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    let mut s = inner.lock().await;
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return;
    };
    let username = account.account_id().to_string();
    let admins = sess.history.admins_to_tell(&username, now_secs());
    if admins.is_empty() || sess.history.revoked() {
        return;
    }
    for (name, key) in &admins {
        if account.ratchet_ref().has_session(key) {
            let to = contact_for(name, key);
            if let Ok(copies) = client.seal_rename(account, &sess.history, &to, &username) {
                sess.history.outbox_push(copies, 0);
            }
        }
    }
    if s.persist().is_ok() {
        spawn_outbox_drain(inner.clone(), client.clone(), 0);
    }
}
