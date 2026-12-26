//! Messages that went out without one of the devices they are for, because the relay had no keys
//! to open a session with it: a device being linked is in its account's roster before it has
//! uploaded any — for as long as its user takes to type a password on it, or for good, if the
//! link is given up.
//!
//! Such a device holds nobody up. The message goes to all the others; what it is owed is written
//! down here, by reference to the message in its thread, and sealed for it once a session with it
//! can be opened ([`Client::seal_owed`](crate::Client::seal_owed)): as the message is then — with
//! what was edited since, and not at all if it is gone. (The history a new device is given at its
//! linking was taken when the link was approved. What was said since then is what is owed.)
//!
//! It gets them in the order they were sent: while something older is owed to it in a conversation
//! — more of it than is queued at once — what is new there is owed to it as well
//! ([`History::owed_before`]).
//!
//! Nothing here holds a message back or shows in a thread, and a build that does not know of it
//! ignores it.

use super::*;

/// How many are kept (oldest forgotten first), and for how long.
const KEPT: usize = 1000;
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// A message one device has not got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    pub msg_id: String,
    /// The conversation: the peer's identity key, or the group's id.
    pub convo: String,
    #[serde(default)]
    pub group: bool,
    /// The device: its mailbox, and the key a session with it has.
    pub mailbox: String,
    pub key: String,
    /// It is one of our own.
    #[serde(default)]
    pub ours: bool,
    pub since: u64,
}

impl History {
    /// These devices have no copy of a message that goes out without them.
    pub(crate) fn owe(&mut self, owed: Vec<Owed>) {
        for one in owed {
            let there = |o: &Owed| o.msg_id == one.msg_id && o.key == one.key;
            if !self.owed.iter().any(there) {
                self.owed.push(one);
            }
        }
        let excess = self.owed.len().saturating_sub(KEPT);
        self.owed.drain(..excess);
    }

    /// There is a copy of `msg_id` for the device at `mailbox` now, or there is to be none.
    pub(crate) fn no_longer_owed(&mut self, msg_id: &str, mailbox: &str) {
        self.owed
            .retain(|o| !(o.msg_id == msg_id && o.mailbox == mailbox));
    }

    /// Is the device `key` owed something in `convo` that goes before `msg_id`? (Not what is on its
    /// way still, to others: that is sealed for it when it is looked at again. One that failed
    /// may never be.)
    pub(crate) fn owed_before(&self, convo: &str, msg_id: &str, key: &str) -> bool {
        self.owed
            .iter()
            .filter(|o| o.key == key && o.convo == convo)
            .take_while(|o| o.msg_id != msg_id)
            .any(|o| self.unsent_by_id(&o.msg_id).is_none())
    }

    /// Is the device `key` owed anything?
    pub fn owes(&self, key: &str) -> bool {
        self.owed.iter().any(|o| o.key == key)
            || self.note_news_for(key)
            || self.untold_at(key).next().is_some()
    }

    /// The conversations in which the device at `mailbox` is owed something, `(conversation, is
    /// a group)`.
    pub fn owed_at(&self, mailbox: &str) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for o in self.owed.iter().filter(|o| o.mailbox == mailbox) {
            if !out.iter().any(|(convo, _)| *convo == o.convo) {
                out.push((o.convo.clone(), o.group));
            }
        }
        for convo in self.untold_at(mailbox) {
            if !out.iter().any(|(c, _)| c == convo) {
                out.push((convo.to_string(), false));
            }
        }
        if self.note_news_for(mailbox) {
            out.push((crate::NOTE_TO_SELF_PEER.to_string(), false));
        }
        out
    }

    /// The message `owed` is about as it was sent, from its thread as it is now. `None`: it is
    /// gone, or its time is up.
    pub(crate) fn as_sent(&self, owed: &Owed, now: u64) -> Option<Unsent> {
        let (m, after) = if owed.group {
            let m = self.group_message(&owed.convo, &owed.msg_id)?;
            let after = self.group_anchor_for(&owed.convo, Some(&owed.msg_id));
            (m, after)
        } else {
            let m = self.message(&owed.convo, &owed.msg_id)?;
            (m, self.anchor_for(&owed.convo, Some(&owed.msg_id)))
        };
        if m.system || m.delete_at.is_some_and(|at| at <= now) {
            return None;
        }
        Some(Unsent {
            msg_id: m.msg_id.clone(),
            convo: owed.convo.clone(),
            username: String::new(),
            group: owed.group,
            body: m.body.clone(),
            reply: m.reply.clone(),
            attachment: m.attachment.clone(),
            forwarded: m.forwarded,
            sticker: m.sticker.clone(),
            picture: None,
            typed_at: m.sent_at,
            sealed: Some(Sealed {
                at: m.sent_at,
                checked_at: now,
                expire_secs: m.delete_at.map_or(0, |at| at.saturating_sub(m.sent_at)),
                devices: Vec::new(),
                own: Vec::new(),
                after,
            }),
            not_for: Vec::new(),
            epoch: m.epoch,
            failed: None,
            posts: Posts::default(),
        })
    }

    /// The conversation with the contact `from` goes on under their key `to`, and so does what
    /// their devices, and ours, are owed in it.
    pub(super) fn owed_moves(&mut self, from: &str, to: &str) {
        let its = self.owed.iter_mut().filter(|o| !o.group && o.convo == from);
        its.for_each(|o| o.convo = to.to_string());
        let its = self.untold.iter_mut().filter(|u| u.convo == from);
        its.for_each(|u| u.convo = to.to_string());
    }

    /// Whatever is owed in `convo` is not any more: nothing can go there.
    pub fn forget_owed(&mut self, convo: &str) {
        self.owed.retain(|o| o.convo != convo);
        self.untold.retain(|u| u.convo != convo);
    }

    /// What is owed in `convo`, oldest first — but not a message that is on its way still: its
    /// devices are looked at again before its copies go.
    pub(crate) fn owed_in(&self, convo: &str) -> Vec<Owed> {
        self.owed
            .iter()
            .filter(|o| o.convo == convo && self.unsent_by_id(&o.msg_id).is_none())
            .cloned()
            .collect()
    }

    /// The conversations something is owed in (`(conversation, is a group)`), and the keys of
    /// the devices it is owed to. What is long past is forgotten.
    pub fn owed_convos(&mut self, now: u64) -> Vec<(String, bool, Vec<String>)> {
        self.owed
            .retain(|o| now.saturating_sub(o.since) < KEEP_SECS);
        let mut out: Vec<(String, bool, Vec<String>)> = Vec::new();
        for o in &self.owed {
            match out.iter_mut().find(|(convo, ..)| *convo == o.convo) {
                Some((.., keys)) if keys.contains(&o.key) => {}
                Some((.., keys)) => keys.push(o.key.clone()),
                None => out.push((o.convo.clone(), o.group, vec![o.key.clone()])),
            }
        }
        for (convo, key) in self.all_untold(now) {
            match out.iter_mut().find(|(c, ..)| c == convo) {
                Some((.., keys)) if keys.iter().any(|k| k == key) => {}
                Some((.., keys)) => keys.push(key.to_string()),
                None => out.push((convo.to_string(), false, vec![key.to_string()])),
            }
        }
        let without = self.note_news_without();
        if !without.is_empty() {
            out.push((crate::NOTE_TO_SELF_PEER.to_string(), false, without));
        }
        out
    }
}
