//! What the primary device has still to pass on to our others.
//!
//! It passes every 1:1 message it receives on to them, in case the sender knows of none but it
//! ([`crate::Client::forward_inbound`]). After a day without a network hundreds come in within
//! seconds, and a copy of each for each device is more than the outbox should hold. So for one
//! device only so many are sealed at a time; the others are put down here, by reference to the
//! message in its thread, and sealed as those are in. In order, and not at all if the message
//! is gone by then.
//!
//! A build that does not know this list ignores it, and what is on it is not passed on: a device
//! is without it only if its sender knew of none but the primary.

use super::*;

/// How many are kept (oldest forgotten first), and for how long.
const KEPT: usize = 5000;
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// A message that came in, to be passed on to one of our devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub(crate) convo: String,
    pub(crate) msg_id: String,
    /// Who sent it, as it came: the device's identity key (the thread keeps only a part of it)
    /// and the name it gave.
    pub(crate) from_key: String,
    #[serde(default)]
    pub(crate) from_username: String,
    /// Our device: its mailbox, and the key a session with it has.
    pub(crate) mailbox: String,
    pub(crate) key: String,
    pub(crate) since: u64,
}

impl History {
    /// `msg_id`, sent by the device `from` (its key, and the name it gave), is passed on to
    /// `device` (mailbox and key) later. Not if it is not in its thread: what this device does not
    /// show it does not pass on by itself.
    pub(crate) fn forward_later(
        &mut self,
        from: (&str, &str),
        msg_id: &str,
        device: &(String, String),
    ) {
        let convo = self.attribute_device(from.0);
        if self.message(&convo, msg_id).is_none() {
            return;
        }
        let now = unix_now();
        self.forwards
            .retain(|f| now.saturating_sub(f.since) < KEEP_SECS);
        self.forwards.push(Forward {
            convo,
            msg_id: msg_id.to_string(),
            from_key: from.0.to_string(),
            from_username: from.1.to_string(),
            mailbox: device.0.clone(),
            key: device.1.clone(),
            since: now,
        });
        let excess = self.forwards.len().saturating_sub(KEPT);
        self.forwards.drain(..excess);
    }

    /// Does something wait to be passed on to the device at `mailbox`?
    pub(crate) fn forwards_wait(&self, mailbox: &str) -> bool {
        self.forwards.iter().any(|f| f.mailbox == mailbox)
    }

    /// The mailboxes something waits for that have nothing in the outbox.
    pub fn forwards_due(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for f in &self.forwards {
            if !out.contains(&f.mailbox) && !self.outbox_holds(&f.mailbox) {
                out.push(f.mailbox.clone());
            }
        }
        out
    }

    /// The next `n` for `mailbox`, taken off the list.
    pub(crate) fn take_forwards(&mut self, mailbox: &str, n: usize) -> Vec<Forward> {
        let mut taken = Vec::new();
        self.forwards.retain(|f| {
            let goes = f.mailbox == mailbox && taken.len() < n;
            if goes {
                taken.push(f.clone());
            }
            !goes
        });
        taken
    }

    /// The conversation with the contact `from` goes on under their key `to`.
    pub(super) fn forwards_move(&mut self, from: &str, to: &str) {
        let its = self.forwards.iter_mut().filter(|f| f.convo == from);
        its.for_each(|f| f.convo = to.to_string());
    }
}
