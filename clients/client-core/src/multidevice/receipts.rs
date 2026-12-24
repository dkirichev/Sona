//! Receipts on their way: to the devices of whoever wrote what came in or was read, and to our own
//! others, which show it as read too. One of a kind waits for a device at a time
//! (`history::receipts`), and what one cannot carry goes with the next.

use super::*;
use crate::history::{As, WaitingReceipt, IDS_AT_ONCE};
use crate::Placed;

impl WaitingReceipt {
    fn payload(&self) -> ChatPayload {
        let ids = self.ids.clone();
        match &self.read_from {
            Some(convo) => ChatPayload::SelfSeen {
                peer_key: convo.clone(),
                ids,
            },
            None => ChatPayload::Receipt {
                ids,
                seen: self.seen,
            },
        }
    }

    fn queued_as(&self) -> As<'_> {
        As {
            peer: self.peer.as_deref(),
            receipt: true,
            ..As::default()
        }
    }
}

impl Client {
    /// Tell the device `key` of `username`'s that the messages `ids` it sent are here: sealed, and
    /// in its place behind what waits for that device ([`Placed`]) — or, if a receipt does, to
    /// go with the next. The caller writes the history.
    ///
    /// To the mailbox of the DEVICE, from the pinned roster ([`History::device_contact`]): the
    /// account's is drained by the primary device alone, which cannot open what is sealed for
    /// another, and the sender would sit on a single tick for ever. No network: this is part of
    /// the delivery loop.
    pub fn place_delivered(
        &self,
        account: &mut Account,
        history: &mut History,
        username: &str,
        key: &str,
        ids: Vec<String>,
    ) -> Result<Placed> {
        let receipt = WaitingReceipt {
            mailbox: history.device_contact(username, key).identity_hash,
            key: key.to_string(),
            read_from: None,
            peer: Some(history.attribute_device(key)),
            seen: false,
            ids,
        };
        let mut placed = Placed::default();
        self.place_receipt(account, history, receipt, &mut placed)?;
        Ok(placed)
    }

    /// Tell every device of `contact`'s that their messages `ids` were read, and our own others
    /// so that they show it: those in `routes` there is a session with. A contact who is blocked
    /// is told nothing. As [`place_delivered`](Self::place_delivered).
    pub fn place_seen(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        ids: Vec<String>,
    ) -> Result<Placed> {
        let me = account.account_id().to_string();
        let (theirs, ours) = routes.apply(history, &contact.username, &me)?;
        history.adopt_self(&ours);
        let mut to = Vec::new();
        for (mailbox, key) in self.others_of(history, &me, &ours.devices)? {
            to.push(WaitingReceipt {
                mailbox,
                key,
                read_from: Some(contact.identity_key.clone()),
                peer: None,
                seen: true,
                ids: ids.clone(),
            });
        }
        for (mailbox, key) in self.mailboxes(&contact.username, &theirs.devices)? {
            to.push(seen_by(contact, mailbox, key, &ids));
        }
        let mut placed = Placed::default();
        for receipt in to {
            self.place_receipt(account, history, receipt, &mut placed)?;
        }
        Ok(placed)
    }

    /// [`place_seen`](Self::place_seen) for the one device a session with the contact is known to
    /// lead to, when nobody can be asked for the others.
    pub fn place_seen_alone(
        &self,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        ids: Vec<String>,
    ) -> Result<Placed> {
        let (mailbox, key) = (contact.identity_hash.clone(), contact.identity_key.clone());
        let receipt = seen_by(contact, mailbox, key, &ids);
        let mut placed = Placed::default();
        self.place_receipt(account, history, receipt, &mut placed)?;
        Ok(placed)
    }

    /// Seal what receipts wait for `mailbox` ([`History::receipts_due`]), into the outbox. True if
    /// there were some: the caller writes the history before it posts.
    pub fn seal_waiting_receipts(
        &self,
        account: &mut Account,
        history: &mut History,
        mailbox: &str,
    ) -> Result<bool> {
        if history.outbox_holds_receipt(mailbox) {
            return Ok(false);
        }
        let mut some = false;
        for r in history.take_receipts(mailbox) {
            if account.ratchet_ref().has_session(&r.key) {
                history.outbox_push_as(vec![seal(account, &r)?], 0, r.queued_as());
                some = true;
            }
        }
        Ok(some)
    }

    fn place_receipt(
        &self,
        account: &mut Account,
        history: &mut History,
        receipt: WaitingReceipt,
        placed: &mut Placed,
    ) -> Result<()> {
        let blocked = receipt
            .peer
            .as_ref()
            .is_some_and(|p| history.peer_blocked(p));
        if receipt.ids.is_empty() || blocked || !account.ratchet_ref().has_session(&receipt.key) {
            return Ok(());
        }
        let Some(mut receipt) = history.receipt_in_turn(receipt) else {
            return Ok(());
        };
        if receipt.ids.len() > IDS_AT_ONCE {
            let ids = receipt.ids.split_off(IDS_AT_ONCE);
            history.receipt_waits(WaitingReceipt {
                ids,
                ..receipt.clone()
            });
            placed.queued = true;
        }
        let env = seal(account, &receipt)?;
        self.place(history, env, receipt.queued_as(), placed);
        Ok(())
    }
}

fn seal(account: &mut Account, r: &WaitingReceipt) -> Result<Envelope> {
    seal_payload_to(account, &r.mailbox, &r.key, &r.payload(), &random_msg_id())
}

/// That `contact`'s messages `ids` were read, for one of their devices.
fn seen_by(contact: &Contact, mailbox: String, key: String, ids: &[String]) -> WaitingReceipt {
    WaitingReceipt {
        mailbox,
        key,
        read_from: None,
        peer: Some(contact.identity_key.clone()),
        seen: true,
        ids: ids.to_vec(),
    }
}
