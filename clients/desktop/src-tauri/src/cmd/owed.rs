//! What a device without keys is owed (`client_core::history::Owed`): it is looked for again now
//! and then, and at once when something comes from it. Its copies are then sealed in a round of
//! the conversation's task ([`super::queue`]), which knows the devices as they are. The edits and
//! deletions it was not told of go by the same clock, sealed by the task for changes
//! ([`super::changes`]).

use std::collections::HashSet;
use std::time::Duration;

use super::off_lock::Snapshot;
use crate::*;

/// How soon a device that had no keys is looked for again, and how rarely in the end: someone is
/// typing a password on it, or it was given up for good.
const FIRST_LOOK_SECS: u64 = 30;
const LAST_LOOK_SECS: u64 = 30 * 60;

/// When the relay is asked again.
#[derive(Default)]
pub(crate) struct Looks {
    /// Conversations whose next round is to see to it.
    pub(crate) due: HashSet<String>,
    /// The next round of changes is to see to those set aside for want of keys, too.
    pub(crate) changes: bool,
    /// Groups of which the page was told that a change does not get out ([`super::group_news`]).
    pub(crate) stuck: HashSet<String>,
    /// The devices that were being looked for last time.
    devices: HashSet<String>,
    wait: u64,
    at: u64,
}

/// The conversations to look at now, `(conversation, is a group)`: all in which something is
/// owed, or none; and the notes, if there is something about them that our other devices were
/// not asked for yet. (`Looks::changes` says whether to look at changes.)
pub(crate) fn look(s: &mut Session, now: u64) -> Vec<(String, bool)> {
    let mut convos = look_for_devices(s, now);
    let notes = (client_core::NOTE_TO_SELF_PEER.to_string(), false);
    if s.history.note_news_waits() && !convos.contains(&notes) {
        convos.push(notes);
    }
    convos
}

fn look_for_devices(s: &mut Session, now: u64) -> Vec<(String, bool)> {
    let mut owed = s.history.owed_convos(now);
    let told = s.history.group_changes_wait_for(now).into_iter();
    owed.extend(told.map(|(group, keys)| (group, true, keys)));
    let again = s.history.taken_back_convos(now).into_iter();
    owed.extend(again.map(|convo| (convo, false, Vec::new())));
    let changes = s.history.changes_wait_for(now);
    let note = s
        .history
        .group_waits_until(now, client_core::multidevice::KEYLESS_NOTED_SECS);
    let nothing = owed.is_empty() && changes.is_empty();
    let messages = owed.iter().flat_map(|(.., keys)| keys).cloned();
    let some_change = !changes.is_empty();
    let devices: HashSet<String> = messages.chain(changes).collect();
    let looks = &mut s.owed;
    if !devices.is_subset(&looks.devices) {
        (looks.wait, looks.at) = (FIRST_LOOK_SECS, 0);
    }
    looks.devices = devices;
    // (Or the clock was set back.)
    if nothing || (now < looks.at && looks.at - now <= LAST_LOOK_SECS) {
        return Vec::new();
    }
    looks.changes |= some_change;
    // (And when a group is to be told that nothing reaches somebody.)
    looks.at = (now + looks.wait).min(note.unwrap_or(u64::MAX));
    looks.wait = (looks.wait * 2).min(LAST_LOOK_SECS);
    due(s, owed.into_iter().map(|(convo, group, _)| (convo, group)))
}

/// Something came from the device `key`, so there is a session with it: where it is owed
/// anything.
pub(crate) fn heard_from(s: &mut Session, key: &str) -> Vec<(String, bool)> {
    s.owed.changes |= s.history.change_waits_for(key);
    let mut its = groups(s.history.group_changes_wait_at(key));
    if s.history.owes(key) {
        let owed = s.history.owed_convos(now_secs()).into_iter();
        let owed = owed.filter(|(.., keys)| keys.iter().any(|k| k == key));
        its.extend(owed.map(|(convo, group, _)| (convo, group)));
    }
    due(s, its.into_iter())
}

/// Everything queued for `mailbox` is in: what else its device is owed goes on.
pub(crate) fn rest(s: &mut Session, mailbox: &str) -> Vec<(String, bool)> {
    s.owed.changes |= s.history.change_waits_for(mailbox);
    let mut rest = groups(s.history.group_changes_wait_at(mailbox));
    rest.extend(s.history.owed_at(mailbox));
    let mut rest = due(s, rest.into_iter());
    // There is room in the outbox again for what had none.
    rest.extend(groups(s.history.groups_to_tell()));
    rest
}

fn groups(ids: Vec<String>) -> Vec<(String, bool)> {
    ids.into_iter().map(|id| (id, true)).collect()
}

/// Seal what may go to `mailbox` now: the receipts that waited for one before them to be in, and,
/// with nothing left in its queue, what is to be passed on to that device of ours.
pub(crate) fn seal_next(s: &mut Session, client: &Client, mailbox: &str) {
    let forwards = s.history.forwards_due().iter().any(|m| m == mailbox);
    if forwards {
        s.open_stickers();
    }
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return;
    };
    let history = &mut sess.history;
    let mut sealed = client.seal_waiting_receipts(account, history, mailbox);
    if forwards {
        let stickers = &sess.stickers;
        let passed = client.forward_waiting(account, history, mailbox, |s| stickers.picture_of(s));
        sealed = sealed.and_then(|some| passed.map(|more| some || more));
    }
    if let Err(e) = &sealed {
        crate::diag!("[outbox] something that waited could not be sealed: {e}");
    }
    if sealed.unwrap_or(true) {
        // (Posted once that is on the disk: the mailbox's task waits for it.)
        let _ = s.change();
    }
}

/// [`seal_next`] for every mailbox something waits for.
pub(crate) fn seal_all(s: &mut Session, client: &Client) {
    let mut mailboxes = s.history.receipts_due();
    mailboxes.extend(s.history.forwards_due());
    for mailbox in mailboxes {
        seal_next(s, client, &mailbox);
    }
}

/// Nothing can go to `convo` any more: nothing is owed there — but to whoever is only blocked,
/// it is, for when they are not. True if a message waits to go there.
pub(crate) fn nobody_there(s: &mut Session, convo: &str) -> bool {
    if !s.history.peer_blocked(convo) {
        s.history.forget_owed(convo);
    }
    s.owed.due.remove(convo);
    let mut waiting = s.history.unsent().iter();
    waiting.any(|m| m.convo == convo && m.failed.is_none())
}

fn due(s: &mut Session, convos: impl Iterator<Item = (String, bool)>) -> Vec<(String, bool)> {
    let convos: Vec<_> = convos.collect();
    let names = convos.iter().map(|(convo, _)| convo.clone());
    s.owed.due.extend(names);
    convos
}

/// Seal what is owed in `convo` and can be by now, ahead of anything new there, and what a block
/// took back; it is posted once it is on the disk.
pub(crate) fn pay(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    snap: &Snapshot,
    routes: &FanRoutes,
    convo: &str,
    username: &str,
) {
    s.owed.due.remove(convo);
    s.open_stickers();
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return;
    };
    let history = &mut sess.history;
    let with_picture = |m| sess.stickers.with_picture(&m).into_owned();
    let client = &snap.client;
    let noted = routes.note_without_keys(account, history, convo, now_secs());
    let sealed = client
        .seal_owed(routes, account, history, convo, username, with_picture)
        .and_then(|some| Ok(client.say_again(routes, account, history, convo)? || some))
        .and_then(|some| Ok(client.seal_untold(routes, account, history, convo)? || some));
    match sealed {
        Ok(false) => {}
        Ok(true) => {
            // (The mailboxes' tasks wait for that.)
            let _ = s.change();
            spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
        }
        Err(e) => crate::diag!("[queue] what a device is owed could not be sealed: {e}"),
    }
    if noted {
        s.change_for_later().soon(inner, Duration::from_secs(1));
        eng().emit("sync", ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Often at first, rarely after a while, and often again for another device.
    #[test]
    fn a_device_without_keys_is_asked_for_ever_more_rarely() {
        let mut s = Session::default();
        let t0 = now_secs();
        let owe = |s: &mut Session, msg_id: &str, key: &str| {
            let mut all = serde_json::to_value(&s.history).unwrap();
            let one = serde_json::json!({
                "msg_id": msg_id, "convo": "bob", "mailbox": key, "key": key, "since": t0,
            });
            match all.get_mut("owed") {
                Some(owed) => owed.as_array_mut().unwrap().push(one),
                None => all["owed"] = serde_json::json!([one]),
            }
            s.history = serde_json::from_value(all).unwrap();
        };
        assert!(look(&mut s, t0).is_empty() && s.owed.due.is_empty());
        owe(&mut s, "m1", "laptop");
        let ticks = (0..3600).step_by(30);
        let looked: Vec<u64> = ticks.filter(|t| !look(&mut s, t0 + t).is_empty()).collect();
        assert_eq!(looked, [0, 30, 90, 210, 450, 930, 1890]);
        assert!(s.owed.due.contains("bob"));
        // Another message for the same device changes nothing; one for another device does.
        owe(&mut s, "m2", "laptop");
        assert!(look(&mut s, t0 + 3620).is_empty());
        owe(&mut s, "m2", "phone");
        assert_eq!(look(&mut s, t0 + 3621).len(), 1);
        let bob = [("bob".to_string(), false)];
        assert!(heard_from(&mut s, "tablet").is_empty());
        assert_eq!(heard_from(&mut s, "phone"), bob);
        assert_eq!(rest(&mut s, "laptop"), bob);
        nobody_there(&mut s, "bob");
        assert!(rest(&mut s, "laptop").is_empty() && s.owed.due.is_empty());
        // Nobody is owed anything for ever.
        owe(&mut s, "m3", "laptop");
        assert!(look(&mut s, t0 + 31 * 24 * 3600).is_empty() && !s.history.owes("laptop"));
    }
}
