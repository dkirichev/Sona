//! A device was unlinked: everybody who knows us is told that there is another list of our devices,
//! and looks it up. They would otherwise do that with the next thing they send us.

use std::time::Duration;

use client_core::Reuse;

use crate::*;

/// Our contacts, by name and key: whom to tell something about ourselves. (Not who is blocked.)
pub(super) fn contacts_to_tell(s: &Session) -> Vec<(String, String)> {
    let contacts = s.history.contacts().into_iter();
    let contacts = contacts.filter(|(_, p)| !p.blocked);
    contacts.map(|(name, p)| (name, p.identity_key)).collect()
}

/// Our list has the number `seq` now: put down for our contacts and the members of our groups. Whom
/// it does not reach finds out as before.
pub(super) fn tell_everybody(s: &mut Session, client: &Client, seq: u64) {
    let mut all = contacts_to_tell(s);
    all.extend(s.history.members_to_tell());
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all.dedup_by(|a, b| a.1 == b.1);
    let Some(account) = s.account.as_mut() else {
        return;
    };
    for (name, key) in &all {
        if !account.ratchet_ref().has_session(key) || !s.history.outbox_has_room() {
            continue;
        }
        let contact = contact_for(name, key);
        if let Ok(copies) = client.seal_devices_changed(account, &s.history, &contact, seq) {
            s.history.outbox_push_to(key, copies);
        }
    }
}

/// How long after a look that got no answer there is another.
const AGAIN: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
];

/// `name` has another list of devices, they say: it is looked up, with its proofs, and stands if it
/// is a later one. One look at a time for each.
pub(crate) fn look_up(inner: &Arc<Mutex<Session>>, s: &mut Session, name: String) {
    let at_it = format!("list {name}");
    let Some(client) = s.client.clone() else {
        return;
    };
    if !s.attr_inflight.insert(at_it.clone()) {
        return;
    }
    let (inner, unlock) = (inner.clone(), s.unlock_seq);
    eng().spawn(async move {
        for wait in AGAIN.into_iter().map(Some).chain([None]) {
            let found = client.look_up(&[&name], Reuse::Never).await;
            let mut s = inner.lock().await;
            if s.unlock_seq != unlock || s.account.is_none() {
                return;
            }
            match (found, wait) {
                (Err(e), Some(wait)) if e.will_pass() => {
                    drop(s);
                    tokio::time::sleep(wait).await;
                    continue;
                }
                (Ok(found), _) => {
                    for (name, (them, update)) in found {
                        let taken = s.history.apply_resolved(&name, &them, &update);
                        crate::diag!(
                            "client: another list of {name}'s devices: {} on it, {}",
                            them.devices.len(),
                            if taken.is_ok() { "taken" } else { "refused" }
                        );
                    }
                    let _ = s.persist();
                }
                _ => {}
            }
            s.attr_inflight.remove(&at_it);
            return;
        }
    });
}
