//! What a device without keys is owed (`client_core::history::Owed`): it is looked for again now
//! and then, and at once when something comes from it. Its copies are then sealed in a round of
//! the conversation's task ([`super::queue`]), which knows the devices as they are. The edits and
//! deletions it was not told of go by the same clock, sealed by the task for changes
//! ([`super::changes`]).

use std::collections::HashSet;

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
    /// The next round of changes is to see to those set aside for want of keys.
    pub(crate) changes: bool,
    /// The devices that were being looked for last time.
    devices: HashSet<String>,
    wait: u64,
    at: u64,
}

/// The conversations to look at now, `(conversation, is a group)`: all in which something is
/// owed, or none. (`Looks::changes` says whether to look at changes.)
pub(crate) fn look(s: &mut Session, now: u64) -> Vec<(String, bool)> {
    let owed = s.history.owed_convos(now);
    let changes = s.history.changes_wait_for(now);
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
    looks.at = now + looks.wait;
    looks.wait = (looks.wait * 2).min(LAST_LOOK_SECS);
    due(s, owed.into_iter().map(|(convo, group, _)| (convo, group)))
}

/// Something came from the device `key`, so there is a session with it: where it is owed
/// anything.
pub(crate) fn heard_from(s: &mut Session, key: &str) -> Vec<(String, bool)> {
    s.owed.changes |= s.history.change_waits_for(key);
    if !s.history.owes(key) {
        return Vec::new();
    }
    let owed = s.history.owed_convos(now_secs()).into_iter();
    let its = owed.filter(|(.., keys)| keys.iter().any(|k| k == key));
    let its: Vec<_> = its.map(|(convo, group, _)| (convo, group)).collect();
    due(s, its.into_iter())
}

/// Everything queued for `mailbox` is in: what else its device is owed goes on.
pub(crate) fn rest(s: &mut Session, mailbox: &str) -> Vec<(String, bool)> {
    s.owed.changes |= s.history.change_waits_for(mailbox);
    let rest = s.history.owed_at(mailbox).into_iter();
    due(s, rest)
}

/// Nothing can go to `convo` any more.
pub(crate) fn forget(s: &mut Session, convo: &str) {
    s.history.forget_owed(convo);
    s.owed.due.remove(convo);
}

fn due(s: &mut Session, convos: impl Iterator<Item = (String, bool)>) -> Vec<(String, bool)> {
    let convos: Vec<_> = convos.collect();
    let names = convos.iter().map(|(convo, _)| convo.clone());
    s.owed.due.extend(names);
    convos
}

/// Seal what is owed in `convo` and can be by now, ahead of anything new there; it is posted
/// once it is on the disk.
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
    match client.seal_owed(routes, account, history, convo, username, with_picture) {
        Ok(false) => {}
        Ok(true) => {
            // (The mailboxes' tasks wait for that.)
            let _ = s.change();
            spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
        }
        Err(e) => crate::diag!("[queue] what a device is owed could not be sealed: {e}"),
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
        forget(&mut s, "bob");
        assert!(rest(&mut s, "laptop").is_empty() && s.owed.due.is_empty());
        // Nobody is owed anything for ever.
        owe(&mut s, "m3", "laptop");
        assert!(look(&mut s, t0 + 31 * 24 * 3600).is_empty() && !s.history.owes("laptop"));
    }
}
