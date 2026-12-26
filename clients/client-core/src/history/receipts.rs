//! Receipts that wait behind another.
//!
//! A receipt goes to a device behind whatever waits for it. While the relay cannot be reached, or
//! refuses, each message that comes in or is read would seal one more: hundreds after a night,
//! each a key and a place in the outbox, for what one of them could say. So one of a kind waits
//! sealed for a device; what is to be said meanwhile is put down here, and goes, all of it in
//! one, once that one is in ([`crate::Client::seal_waiting_receipts`]).
//!
//! **One that goes at once** (nothing waits for its device) is posted without a place in the
//! outbox: most of what is ever posted is receipts, and each would have the whole history written
//! once more to take it off again. It is put down here instead, in the write that has the message
//! it is for, and taken off when the relay has it, without a write of its own. If its post does not
//! get through, the same envelope goes in front of what was queued for its device since: it was
//! sealed before all of that, and should its first post arrive after all, the other is a repeat of
//! it and no more. If the process ends first, or the vault locks, that is done at the next unlock.
//! Without it a relay that went away as somebody read left a tick behind for good: nothing else
//! says again that a message was read.
//!
//! The oldest are forgotten when there are too many. A build that does not know these lists
//! ignores them: some ticks stay behind.

use super::*;
use protocol_types::Envelope;

/// How many ids one receipt carries: it has to fit into one message (`textlimit`).
pub(crate) const IDS_AT_ONCE: usize = 400;
/// How many ids are kept, over all devices.
const IDS_KEPT: usize = 20_000;

/// What a device is still to be told of messages that came in or were read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingReceipt {
    pub(crate) mailbox: String,
    pub(crate) key: String,
    /// One of our own devices: the messages of this conversation were read here (`seen`), or, sent
    /// from here, have arrived. Else it is the device of the contact who sent them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) read_from: Option<String>,
    /// The contact's conversation key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) peer: Option<String>,
    #[serde(default)]
    pub(crate) seen: bool,
    pub(crate) ids: Vec<String>,
}

/// A receipt that is being posted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ReceiptOut {
    envelope: Envelope,
    at: u64,
    pub(super) receipt: WaitingReceipt,
}

/// A post that has not ended by then was never made (the socket closed before what it answers was
/// acknowledged), and more may have gone to its device since: it is sealed again.
const OUT_FOR_SECS: u64 = 600;

impl ReceiptOut {
    fn never_made(&self, now: u64) -> bool {
        now.saturating_sub(self.at) > OUT_FOR_SECS
    }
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

    /// `r` is about to be posted as `envelope`: [`receipts_in`](Self::receipts_in) or
    /// [`receipts_lost`](Self::receipts_lost) says what came of it.
    pub(crate) fn receipt_goes(&mut self, envelope: Envelope, r: &WaitingReceipt) {
        self.receipts_out.push(ReceiptOut {
            envelope,
            at: unix_now(),
            receipt: r.clone(),
        });
    }

    /// The relay has the receipts that were posted as the envelopes `ids`.
    pub fn receipts_in(&mut self, ids: &[String]) {
        self.receipts_out
            .retain(|r| !ids.contains(&r.envelope.msg_id));
    }

    /// The relay may not have those: the outbox posts them, first of all. True if there are some:
    /// it is to be drained. (Nothing need be written before that: a history from the disk does the
    /// same.)
    pub fn receipts_lost(&mut self, ids: &[String]) -> bool {
        let lost = self.no_longer_out(|r| ids.contains(&r.envelope.msg_id));
        let some = !lost.is_empty();
        self.go_first(lost);
        some
    }

    /// The history was opened from the disk: nothing it says is being posted is.
    pub(super) fn receipts_reopened(&mut self) {
        self.seal_never_made_again();
        let lost = self.no_longer_out(|_| true);
        self.go_first(lost);
    }

    fn no_longer_out(&mut self, which: impl Fn(&ReceiptOut) -> bool) -> Vec<ReceiptOut> {
        let all = std::mem::take(&mut self.receipts_out);
        let (these, out) = all.into_iter().partition(which);
        self.receipts_out = out;
        these
    }

    fn go_first(&mut self, lost: Vec<ReceiptOut>) {
        for r in lost.into_iter().rev() {
            self.outbox_push_first(r.envelope, r.receipt.queued_as());
        }
    }

    fn seal_never_made_again(&mut self) {
        let now = unix_now();
        for r in self.no_longer_out(|r| r.never_made(now)) {
            self.receipt_waits(r.receipt);
        }
    }

    /// The mailboxes receipts wait for that could go now.
    pub fn receipts_due(&self) -> Vec<String> {
        let now = unix_now();
        let never_made = self.receipts_out.iter().filter(|r| r.never_made(now));
        let never_made = never_made.map(|r| &r.receipt);
        let mut out: Vec<String> = Vec::new();
        for r in self.waiting_receipts.iter().chain(never_made) {
            if !out.contains(&r.mailbox) && !self.outbox_holds_receipt(&r.mailbox) {
                out.push(r.mailbox.clone());
            }
        }
        out
    }

    /// What waits for `mailbox`, taken off the list: as much as one receipt of each carries.
    pub(crate) fn take_receipts(&mut self, mailbox: &str) -> Vec<WaitingReceipt> {
        self.seal_never_made_again();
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
        self.receipts_out
            .retain(|r| r.receipt.peer.as_deref() != Some(peer));
        self.waiting_receipts
            .retain(|r| r.peer.as_deref() != Some(peer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::unsent_tests::env;

    fn receipt(id: &str) -> WaitingReceipt {
        WaitingReceipt {
            mailbox: env(1, "").to.as_str().to_string(),
            key: "key".into(),
            read_from: None,
            peer: Some("bob".into()),
            seen: true,
            ids: vec![id.into()],
        }
    }

    fn queued(h: &History) -> Vec<String> {
        let all = h.outbox_for(env(1, "").to.as_str()).into_iter();
        all.map(|e| e.msg_id).collect()
    }

    /// One whose post failed goes as it was sealed, before what was sealed after it; the history
    /// a process left behind that did not see the end of the post does the same.
    #[test]
    fn one_whose_post_failed_goes_before_what_was_sealed_since() {
        let mut h = History::new();
        h.receipt_goes(env(1, "receipt"), &receipt("m"));
        h.outbox_push(vec![env(1, "text")], 0);
        assert!(!h.receipts_lost(&["another".into()]));
        let left = History::open(&[7; 32], &h.seal(&[7; 32]));
        assert!(h.receipts_lost(&["receipt".into()]));
        for mut h in [h, left] {
            assert_eq!(queued(&h), ["receipt", "text"]);
            assert!(h.outbox_holds_receipt(env(1, "").to.as_str()));
            // (Taken back by a block like any other, and forgotten.)
            h.withdraw_from("bob", "bob", &[]);
            assert_eq!(queued(&h), ["text"]);
            assert!(h.receipts_due().is_empty() && h.receipts_out.is_empty());
        }
    }

    /// One the relay has is not told again; nor is one to somebody who is blocked meanwhile.
    #[test]
    fn one_that_is_in_or_taken_back_does_not_go_again() {
        let mut h = History::new();
        h.receipt_goes(env(1, "one"), &receipt("m"));
        h.receipt_goes(env(1, "two"), &receipt("n"));
        h.receipts_in(&["one".into()]);
        h.drop_receipts_for("bob");
        assert!(!h.receipts_lost(&["one".into(), "two".into()]));
        assert!(queued(&h).is_empty() && h.receipts_due().is_empty());
    }

    /// One that is said to be on its way for more than ten minutes never went, and more may have
    /// gone since: it is sealed again.
    #[test]
    fn one_whose_post_never_ended_is_sealed_again() {
        let mut h = History::new();
        h.receipt_goes(env(1, "never"), &receipt("m"));
        let mailbox = receipt("m").mailbox;
        assert!(h.receipts_due().is_empty());
        assert!(h.take_receipts(&mailbox).is_empty());
        h.receipts_out[0].at -= OUT_FOR_SECS + 1;
        let left = History::open(&[7; 32], &h.seal(&[7; 32]));
        for mut h in [h, left] {
            assert_eq!(h.receipts_due(), [mailbox.as_str()]);
            assert_eq!(h.take_receipts(&mailbox), [receipt("m")]);
            assert!(h.receipts_due().is_empty() && h.receipts_out.is_empty());
            assert!(queued(&h).is_empty());
        }
    }
}
