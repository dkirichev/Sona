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

/// How many are kept for each device (its oldest forgotten first), and for how long. One that is
/// off for a month takes nothing from the others.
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
        let its = |f: &Forward| f.mailbox == device.0;
        if self.forwards.iter().filter(|f| its(f)).count() > KEPT {
            let oldest = self.forwards.iter().position(its);
            self.forwards.remove(oldest.expect("there are some"));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A tablet that is off for weeks, and a laptop that was only just closed: what waits for the
    /// tablet does not push out what waits for the laptop, nor the other way round.
    #[test]
    fn what_waits_for_one_device_takes_no_room_from_another() {
        let mut h = History::new();
        h.record("bob", Direction::Incoming, "first", "hi", 1);
        h.record("bob", Direction::Incoming, "m", "hi", 2);
        let device = |name: &str| (format!("at {name}"), name.to_string());
        let (tablet, laptop) = (device("tablet"), device("laptop"));
        let from = ("bob", "bob");
        h.forward_later(from, "first", &laptop);
        h.forward_later(from, "first", &tablet);
        for _ in 0..KEPT - 1 {
            h.forward_later(from, "m", &tablet);
        }
        let count = |h: &History, to: &str| h.forwards.iter().filter(|f| f.key == to).count();
        assert_eq!((count(&h, "tablet"), count(&h, "laptop")), (KEPT, 1));
        h.forward_later(from, "m", &tablet);
        h.forward_later(from, "m", &laptop);
        assert_eq!((count(&h, "tablet"), count(&h, "laptop")), (KEPT, 2));
        let next = |h: &mut History, at: &str| h.take_forwards(at, 1).pop().unwrap().msg_id;
        assert_eq!(next(&mut h, "at laptop"), "first");
        assert_eq!(next(&mut h, "at tablet"), "m", "its own oldest went");
    }
}
