//! Receipts that came before the message they are for.
//!
//! A message sent from one of our devices reaches our others as a copy that waits out a few
//! seconds of privacy jitter; the recipient's "delivered" or "seen" goes to all our devices
//! at once, and usually gets to the others first. It found no message to mark, and the copy
//! then showed one tick for good. Kept here instead, and applied when the copy lands — or, if
//! the receipt is from a device of theirs this one has not heard of yet, when their roster
//! says whose it is.

use super::*;

/// How many are kept (oldest forgotten first), and for how long: a copy that has not come
/// within a day is not coming.
const KEPT: usize = 256;
const KEEP_SECS: u64 = 24 * 3600;

/// One message id a receipt named that this device does not have (yet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct EarlyReceipt {
    /// The identity key of the device that sent it.
    device: String,
    msg_id: String,
    status: DeliveryStatus,
    at: u64,
}

impl History {
    /// A receipt from `device` for a message not in its account's thread here.
    pub(super) fn keep_early_receipt(
        &mut self,
        device: &str,
        msg_id: &str,
        status: DeliveryStatus,
    ) {
        // Only an account with other devices is sent copies; ids are the peer's to choose.
        if !self.has_other_devices() || msg_id.len() > 64 {
            return;
        }
        let now = unix_now();
        self.early_receipts
            .retain(|r| now.saturating_sub(r.at) < KEEP_SECS);
        if let Some(r) = self
            .early_receipts
            .iter_mut()
            .find(|r| r.msg_id == msg_id && r.device == device)
        {
            r.status = r.status.max(status);
            return;
        }
        if self.early_receipts.len() >= KEPT {
            self.early_receipts.remove(0);
        }
        self.early_receipts.push(EarlyReceipt {
            device: device.to_string(),
            msg_id: msg_id.to_string(),
            status,
            at: now,
        });
    }

    /// Apply what was kept and can be by now: a message was recorded, or a roster pinned.
    pub(super) fn apply_early_receipts(&mut self) {
        if self.early_receipts.is_empty() {
            return;
        }
        for r in std::mem::take(&mut self.early_receipts) {
            let peer = self.attribute_device(&r.device);
            let marked = self
                .conversations
                .get_mut(&peer)
                .and_then(|c| c.messages.iter_mut().find(|m| m.msg_id == r.msg_id))
                .filter(|m| m.direction == Direction::Outgoing)
                .map(|m| m.status = m.status.max(r.status));
            if marked.is_none() {
                self.early_receipts.push(r);
            }
        }
    }

    /// Does this account have a device besides this one, as far as is known here?
    pub(super) fn has_other_devices(&self) -> bool {
        !self.is_primary_device()
            || self.self_roster_seq.is_some()
            || self.self_primary_key.as_ref().is_some_and(|me| {
                self.contact_rosters
                    .values()
                    .any(|r| r.primary_key == *me && r.devices.len() > 1)
            })
    }
}
