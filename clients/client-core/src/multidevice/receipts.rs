//! Receipts on their way: to the devices of whoever wrote what came in or was read, and to our own
//! others, which show it as read too. One of a kind waits for a device at a time
//! (`history::receipts`), and what one cannot carry goes with the next. None of it is lost with a
//! post that fails: one is put down until the relay has it.

use super::*;
use crate::history::{As, Delivered, OwnNews, WaitingReceipt, IDS_AT_ONCE};
use crate::Placed;

impl WaitingReceipt {
    fn payload(&self) -> ChatPayload {
        let ids = self.ids.clone();
        match &self.read_from {
            Some(convo) if self.seen => ChatPayload::SelfSeen {
                peer_key: convo.clone(),
                ids,
            },
            Some(convo) => ChatPayload::SelfNews(OwnNews {
                delivered: vec![Delivered {
                    convo: convo.clone(),
                    ids,
                }],
                ..Default::default()
            }),
            None => ChatPayload::Receipt {
                ids,
                seen: self.seen,
            },
        }
    }

    pub(crate) fn queued_as(&self) -> As<'_> {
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

    /// Tell every device of `contact`'s known here that their messages `ids` were read, and our own
    /// others so that they show it: those there is a session with. No network: it is said, and on
    /// record, in the hold that has it read here, whatever becomes of the relay and this process
    /// after that. A contact who is blocked is told nothing. As
    /// [`place_delivered`](Self::place_delivered); also whom it was for.
    /// ([`place_seen_rest`](Self::place_seen_rest) is for the devices not known here.)
    pub fn place_seen(
        &self,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        ids: &[String],
    ) -> Result<(Placed, Vec<(String, String)>)> {
        let ours = self.own_others(account, history)?;
        let theirs = self.known_devices(history, &contact.username, &contact.identity_key)?;
        self.place_seen_for(account, history, contact, ids, (ours, theirs))
    }

    /// The same for the devices in `routes`, but those that were `told` already; and whom it was
    /// for.
    pub fn place_seen_rest(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        ids: &[String],
        told: &[(String, String)],
    ) -> Result<(Placed, Vec<(String, String)>)> {
        let me = account.account_id().to_string();
        let (theirs, ours) = routes.apply(history, &contact.username, &me)?;
        history.adopt_self(&ours);
        let mut ours = self.others_of(history, &me, &ours.devices)?;
        let mut theirs = self.mailboxes(&contact.username, &theirs.devices)?;
        ours.retain(|to| !told.contains(to));
        theirs.retain(|to| !told.contains(to));
        self.place_seen_for(account, history, contact, ids, (ours, theirs))
    }

    #[allow(clippy::type_complexity)]
    fn place_seen_for(
        &self,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        ids: &[String],
        (ours, theirs): (Vec<(String, String)>, Vec<(String, String)>),
    ) -> Result<(Placed, Vec<(String, String)>)> {
        let convo = &contact.identity_key;
        let (mut placed, mut told) = (Placed::default(), Vec::new());
        let ours = ours.into_iter().map(|to| (to, true));
        for (to, is_ours) in ours.chain(theirs.into_iter().map(|to| (to, false))) {
            if !account.ratchet_ref().has_session(&to.1) {
                continue;
            }
            let receipt = WaitingReceipt {
                mailbox: to.0.clone(),
                key: to.1.clone(),
                read_from: is_ours.then(|| convo.clone()),
                peer: (!is_ours).then(|| convo.clone()),
                seen: true,
                ids: ids.to_vec(),
            };
            self.place_receipt(account, history, receipt, &mut placed)?;
            told.push(to);
        }
        Ok((placed, told))
    }

    /// Tell our own other devices, and nobody else, that the messages `ids` of `convo`, a contact's
    /// or a group's, were read here (`seen`) — or, sent from here, have arrived
    /// ([`History::first_heard_arrived`]): those known here there is a session with. As
    /// [`place_delivered`](Self::place_delivered), without a network.
    pub fn place_for_our_others(
        &self,
        account: &mut Account,
        history: &mut History,
        convo: &str,
        ids: &[String],
        seen: bool,
    ) -> Result<Placed> {
        let mut placed = Placed::default();
        for (mailbox, key) in self.own_others(account, history)? {
            let receipt = WaitingReceipt {
                mailbox,
                key,
                read_from: Some(convo.to_string()),
                peer: None,
                seen,
                ids: ids.to_vec(),
            };
            self.place_receipt(account, history, receipt, &mut placed)?;
        }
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
        self.place(history, env.clone(), receipt.queued_as(), placed);
        if self.goes_now(placed, &env.msg_id) {
            history.receipt_goes(env, &receipt);
        }
        Ok(())
    }
}

fn seal(account: &mut Account, r: &WaitingReceipt) -> Result<Envelope> {
    seal_payload_to(account, &r.mailbox, &r.key, &r.payload(), &random_msg_id())
}
