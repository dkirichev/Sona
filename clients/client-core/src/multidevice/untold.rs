//! What a device without keys misses of a reaction, a pin or the timer in a conversation with a
//! contact, and what it is told of it once it has some (see `history::untold`).

use super::*;
use crate::history::{Owed, Setting};

/// Did the relay answer that it has no keys to open a session with a device: nothing at its mailbox
/// yet, or a mailbox with none in it? (No answer, or a refusal, says nothing of the device.)
pub(super) fn has_no_keys(e: &ClientError) -> bool {
    let conflict = match e {
        ClientError::Status(409) => true,
        ClientError::Http(e) => e.status() == Some(reqwest::StatusCode::CONFLICT),
        _ => false,
    };
    conflict || e.is_not_found()
}

impl Client {
    /// `fan` tells of `what` in the conversation with `contact`: the devices it went out without
    /// are told later.
    pub(super) fn note_untold(
        &self,
        history: &mut History,
        contact: &Contact,
        what: &Setting,
        fan: &Fanout,
    ) {
        for (device, ours) in &fan.without {
            history.leave_untold(&contact.identity_key, what, device.clone(), *ours);
        }
    }

    /// `fan` is a message to `contact`, recorded under its id: the devices it goes out without are
    /// owed it.
    pub(super) fn owe_message(&self, history: &mut History, contact: &Contact, fan: &Fanout) {
        let owed = fan.without.iter().map(|((mailbox, key), ours)| Owed {
            msg_id: fan.msg_id.clone(),
            convo: contact.identity_key.clone(),
            group: false,
            mailbox: mailbox.clone(),
            key: key.clone(),
            ours: *ours,
            since: now(),
        });
        history.owe(owed.collect());
    }

    /// Tell the devices in `routes` what they were not told of in `convo` and can be by now, into
    /// the outbox: how it stands, behind the messages they are owed, and while no more than
    /// [`OWED_AT_ONCE`] wait for them. A device that is no longer there is told nothing, and the
    /// contact nothing while they are blocked. True if the history changed: as
    /// [`seal_owed`](Self::seal_owed), which goes first.
    pub fn seal_untold(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        convo: &str,
    ) -> Result<bool> {
        let untold = history.untold_in(convo);
        if untold.is_empty() {
            return Ok(false);
        }
        let (theirs, ours) = self.all_targets(routes, history)?;
        let theirs = theirs.concat();
        let blocked = history.peer_blocked(convo);
        let mut changed = false;
        for u in untold {
            let device = (u.mailbox.clone(), u.key.clone());
            let there = if u.ours { &ours } else { &theirs }.contains(&device);
            let what = history.stands_now(convo, &u.what, u.ours);
            if let Some(payload) = what.filter(|_| there) {
                if (blocked && !u.ours)
                    || !account.ratchet_ref().has_session(&u.key)
                    || history.outbox_count(&u.mailbox) >= OWED_AT_ONCE
                    || history.owed_a_message(convo, &u.key)
                {
                    continue;
                }
                let id = random_msg_id();
                let sealed = seal_payload_to(account, &u.mailbox, &u.key, &payload, &id)?;
                match u.ours {
                    true => history.outbox_push(vec![sealed], 0),
                    false => history.outbox_push_setting(convo, &u.what, vec![sealed]),
                }
            }
            history.told_after_all(&u);
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "No keys" is what the relay says of a device, not that it says nothing, or not now.
    #[test]
    fn no_answer_is_not_no_keys() {
        for (status, none) in [(404, true), (409, true), (429, false), (503, false)] {
            assert_eq!(has_no_keys(&ClientError::Status(status)), none, "{status}");
        }
        assert!(!has_no_keys(&ClientError::Protocol("no route".into())));
    }
}
