//! Receipts that wait behind another.
//!
//! A receipt goes to a device behind whatever waits for it. While the relay cannot be reached, or
//! refuses, each message that comes in or is read would seal one more: hundreds after a night,
//! each a key and a place in the outbox, for what one of them could say. So one of a kind waits
//! sealed for a device; what is to be said meanwhile is put down here, and goes, all of it in
//! one, once that one is in ([`crate::Client::seal_waiting_receipts`]).
//!
//! The oldest are forgotten when there are too many. A build that does not know this list
//! ignores it: some ticks stay behind.

use super::*;

/// How many ids one receipt carries: it has to fit into one message (`textlimit`).
pub(crate) const IDS_AT_ONCE: usize = 400;
/// How many ids are kept, over all devices.
const IDS_KEPT: usize = 20_000;

/// What a device is still to be told of messages that came in or were read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingReceipt {
    pub(crate) mailbox: String,
    pub(crate) key: String,
    /// One of our own devices: the messages of this conversation were read here. Else it is the
    /// device of the contact who sent them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) read_from: Option<String>,
    /// The contact's conversation key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) peer: Option<String>,
    #[serde(default)]
    pub(crate) seen: bool,
    pub(crate) ids: Vec<String>,
}

impl WaitingReceipt {
    fn same(&self, other: &Self) -> bool {
        let of = |r: &Self| {
            let (key, from) = (r.key.clone(), r.read_from.clone());
            (r.mailbox.clone(), key, from, r.seen)
        };
        of(self) == of(other)
    }
}

impl History {
    /// If a receipt waits for that device already, `r` is put down here and goes with the next.
    /// Else it is handed back: to be sealed now.
    pub(crate) fn receipt_in_turn(&mut self, r: WaitingReceipt) -> Option<WaitingReceipt> {
        let its = |w: &WaitingReceipt| w.mailbox == r.mailbox;
        if !self.waiting_receipts.iter().any(its) && !self.outbox_holds_receipt(&r.mailbox) {
            return Some(r);
        }
        self.receipt_waits(r);
        None
    }

    /// Put `r` down here.
    pub(crate) fn receipt_waits(&mut self, r: WaitingReceipt) {
        match self.waiting_receipts.iter_mut().find(|w| w.same(&r)) {
            Some(w) => w.ids.extend(r.ids),
            None => self.waiting_receipts.push(r),
        }
        let all = &mut self.waiting_receipts;
        let mut excess = all.iter().map(|w| w.ids.len()).sum::<usize>();
        excess = excess.saturating_sub(IDS_KEPT);
        for w in all.iter_mut() {
            let n = excess.min(w.ids.len());
            w.ids.drain(..n);
            excess -= n;
        }
        all.retain(|w| !w.ids.is_empty());
    }

    /// The mailboxes receipts wait for that could go now.
    pub fn receipts_due(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in &self.waiting_receipts {
            if !out.contains(&r.mailbox) && !self.outbox_holds_receipt(&r.mailbox) {
                out.push(r.mailbox.clone());
            }
        }
        out
    }

    /// What waits for `mailbox`, taken off the list: as much as one receipt of each carries.
    pub(crate) fn take_receipts(&mut self, mailbox: &str) -> Vec<WaitingReceipt> {
        let mut taken = Vec::new();
        for r in self
            .waiting_receipts
            .iter_mut()
            .filter(|r| r.mailbox == mailbox)
        {
            let n = r.ids.len().min(IDS_AT_ONCE);
            taken.push(WaitingReceipt {
                ids: r.ids.drain(..n).collect(),
                ..r.clone()
            });
        }
        self.waiting_receipts.retain(|r| !r.ids.is_empty());
        taken
    }

    /// The contact `peer` is blocked: they are told nothing more.
    pub(crate) fn drop_receipts_for(&mut self, peer: &str) {
        self.waiting_receipts
            .retain(|r| r.peer.as_deref() != Some(peer));
    }
}
