//! A reaction, a pin or the timer of a conversation with a contact that went out without one of
//! the devices it is for, because the relay had no keys to open a session with it (see `owed`: a
//! device that is being linked). Such a device stops nobody: all the others are told, and what
//! this one was not told of is put down here, to go behind the messages it is owed.
//!
//! It is told how it stands by then ([`crate::Client::seal_untold`]), so only what it is about is
//! kept, once however often it was changed.
//!
//! A build that does not know of this list ignores it: that device is not told.

use super::*;
use crate::ChatPayload;

/// How many are kept (oldest forgotten first), and for how long: as what is owed.
const KEPT: usize = 1000;
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// What a device was not told of, and which device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UntoldTo {
    pub(crate) convo: String,
    pub(crate) what: Setting,
    pub(crate) mailbox: String,
    pub(crate) key: String,
    /// It is one of our own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ours: bool,
    since: u64,
}

impl History {
    /// The device `key` at `mailbox` was not told of `what` in `convo`.
    pub(crate) fn leave_untold(
        &mut self,
        convo: &str,
        what: &Setting,
        (mailbox, key): (String, String),
        ours: bool,
    ) {
        self.untold
            .retain(|u| !(u.convo == convo && u.what == *what && u.key == key));
        self.untold.push(UntoldTo {
            convo: convo.to_string(),
            what: what.clone(),
            mailbox,
            key,
            ours,
            since: unix_now(),
        });
        let excess = self.untold.len().saturating_sub(KEPT);
        self.untold.drain(..excess);
    }

    /// What some device was not told of in `convo`, oldest first.
    pub(crate) fn untold_in(&self, convo: &str) -> Vec<UntoldTo> {
        let its = self.untold.iter().filter(|u| u.convo == convo);
        its.cloned().collect()
    }

    /// It has been told, or there is nothing to tell any more.
    pub(crate) fn told_after_all(&mut self, one: &UntoldTo) {
        self.untold.retain(|u| u != one);
    }

    /// Is a message owed to the device `key` in `convo`? What was done to it is told after that.
    pub(crate) fn owed_a_message(&self, convo: &str, key: &str) -> bool {
        self.owed.iter().any(|o| o.convo == convo && o.key == key)
    }

    /// How `what` in `convo` stands, for the contact's device or (`ours`) for one of our own.
    /// `None`: the message is gone.
    pub(crate) fn stands_now(
        &self,
        convo: &str,
        what: &Setting,
        ours: bool,
    ) -> Option<ChatPayload> {
        let said = self.as_it_stands(convo, what, unix_now())?;
        if !ours {
            return Some(said);
        }
        let peer_key = convo.to_string();
        Some(match said {
            ChatPayload::Timer { secs, .. } => ChatPayload::SelfTimer {
                peer_key,
                secs,
                set: self.timer_set(convo),
            },
            ChatPayload::PinMsg { msg_id, pin } => ChatPayload::SelfPinMsg {
                peer_key,
                msg_id,
                pin,
            },
            ChatPayload::Reaction {
                target_msg_id,
                emoji,
                add,
                ..
            } => ChatPayload::SelfReaction {
                peer_key,
                target_msg_id,
                emoji,
                add,
            },
            other => other,
        })
    }

    /// The conversation with the contact `from` goes on under their key `to`.
    pub(super) fn untold_moves(&mut self, from: &str, to: &str) {
        let its = self.untold.iter_mut().filter(|u| u.convo == from);
        its.for_each(|u| u.convo = to.to_string());
    }

    /// The conversations in which the device with this key, or at this mailbox, was not told of
    /// something.
    pub(super) fn untold_at<'a>(&'a self, device: &'a str) -> impl Iterator<Item = &'a str> {
        let its = move |u: &&UntoldTo| u.key == device || u.mailbox == device;
        self.untold.iter().filter(its).map(|u| u.convo.as_str())
    }

    /// All there are: the conversation, and the device's key. What is long past is forgotten.
    pub(super) fn all_untold(&mut self, now: u64) -> impl Iterator<Item = (&str, &str)> {
        self.untold
            .retain(|u| now.saturating_sub(u.since) < KEEP_SECS);
        self.untold.iter().map(|u| (&*u.convo, &*u.key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It goes on with the conversation when the contact has another key, and ends with it: our
    /// timer is none then, and theirs is not.
    #[test]
    fn it_moves_and_ends_with_the_conversation() {
        let mut h = History::new();
        h.pin_contact("bob", "old", false);
        let device = ("mailbox".to_string(), "laptop".to_string());
        h.leave_untold("old", &Setting::timer(), device, false);
        h.outbox_moves("old", "new");
        assert!(h.untold_in("old").is_empty());
        assert_eq!(h.untold_in("new").len(), 1);
        h.delete_conversation("new");
        assert!(h.untold_in("new").is_empty());
    }
}
