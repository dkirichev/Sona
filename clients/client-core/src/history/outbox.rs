//! How much the outbox holds, and that it forgets nothing.
//!
//! What is in it is sealed: its key is spent, and an envelope dropped here is something its
//! device never gets — a message, an edit, somebody taken out of a group — with nobody told. So
//! an envelope leaves the outbox only when the relay has it, or will never take it, or when the
//! user takes back what it says ([`History::cancel_unsent`], a block). Nothing is dropped to
//! make room.
//!
//! The file it is written in, whole, each time is kept in bounds from the other end: **no more
//! is sealed while enough of it waits**. Everything that can come in numbers waits, unsealed
//! and by reference, where it is recorded anyway:
//!
//! * messages, typed ([`Unsent`]): so many of a conversation at a time, and one while the outbox
//!   is full ([`History::outbox_has_room`]);
//! * edits and deletions ([`PendingChange`]), what a group is told ([`GroupNews`]), what a device is owed ([`Owed`]), what our other
//!   devices are to be told of the notes ([`NoteNews`]), what the primary device passes on to
//!   them (see `forwards`): so many at a time for one device, the next once those are in;
//! * receipts: one at a time for one device, whatever comes meanwhile goes with the next (see
//!   `receipts`).
//!
//! What is left are things done one by one by hand to a contact, with the relay there to ask: a
//! reaction, a pin, a timer. (What a block takes back of those comes back with the unblock: see
//! `taken_back`.)

use super::*;
use protocol_types::Envelope;

/// No more than one message of a conversation is sealed while the outbox holds this many
/// envelopes (large ones count for several: [`History::outbox_load`]).
pub const OUTBOX_FULL: usize = 384;

/// What an envelope is queued as, beyond itself.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct As<'a> {
    /// It changes our message with this id.
    pub about: Option<&'a str>,
    /// It is for a device of this contact's, and theirs alone: what a block takes back.
    pub peer: Option<&'a str>,
    /// It is a receipt.
    pub receipt: bool,
    /// It says how this stands.
    pub setting: Option<&'a Setting>,
}

impl As<'_> {
    fn item(&self, envelope: Envelope, due_at: u64) -> OutboxItem {
        OutboxItem {
            envelope,
            due_at,
            about: self.about.map(str::to_string),
            setting: self.setting.cloned(),
            peer: self.peer.map(str::to_string),
            receipt: self.receipt,
        }
    }
}

impl History {
    /// Queue sealed envelopes for durable delivery at/after `due_at` (unix seconds).
    /// The caller persists; the drain loop posts them and [`Self::outbox_ack`]s each
    /// accepted one.
    pub fn outbox_push(&mut self, envelopes: Vec<Envelope>, due_at: u64) {
        self.outbox_push_as(envelopes, due_at, As::default());
    }

    /// [`outbox_push`](Self::outbox_push) for what changes our message `about`.
    pub(crate) fn outbox_push_about(
        &mut self,
        envelopes: Vec<Envelope>,
        due_at: u64,
        about: Option<&str>,
    ) {
        let what = As {
            about,
            ..As::default()
        };
        self.outbox_push_as(envelopes, due_at, what);
    }

    /// [`outbox_push`](Self::outbox_push) for the devices of the contact `peer`: taken back if
    /// they are blocked before it went.
    pub fn outbox_push_to(&mut self, peer: &str, envelopes: Vec<Envelope>) {
        let peer = Some(peer);
        self.outbox_push_as(
            envelopes,
            0,
            As {
                peer,
                ..As::default()
            },
        );
    }

    /// [`outbox_push_to`](Self::outbox_push_to) for what says how `setting` stands in the
    /// conversation with `peer`: after a block it is told again.
    pub fn outbox_push_setting(&mut self, peer: &str, setting: &Setting, envelopes: Vec<Envelope>) {
        let what = As {
            peer: Some(peer),
            setting: Some(setting),
            ..As::default()
        };
        self.outbox_push_as(envelopes, 0, what);
    }

    pub(crate) fn outbox_push_as(&mut self, envelopes: Vec<Envelope>, due_at: u64, what: As) {
        let queued = envelopes.into_iter();
        self.outbox.extend(queued.map(|e| what.item(e, due_at)));
    }

    /// Queue `envelope` before everything else: it was sealed before what waits for its device.
    pub(super) fn outbox_push_first(&mut self, envelope: Envelope, what: As) {
        self.outbox.insert(0, what.item(envelope, 0));
    }

    /// Is there room for more than one message of each conversation?
    pub fn outbox_has_room(&self) -> bool {
        self.outbox_load() < OUTBOX_FULL
    }

    /// Does a receipt wait for `mailbox`?
    pub(crate) fn outbox_holds_receipt(&self, mailbox: &str) -> bool {
        let its = |i: &OutboxItem| i.receipt && i.envelope.to.as_str() == mailbox;
        self.outbox.iter().any(its)
    }

    /// The contact `peer` (`username`) is blocked: what waits for their devices (`theirs`: mailbox
    /// and key) goes no more. What waits for them as a member of a group is the group's, and
    /// stays. Nothing of it is forgotten: a message they were owed is owed again, an edit or a
    /// deletion set aside for them, and a reaction, a pin or the timer told again, for when they
    /// are not blocked any more. Those changes are returned: the user believes that they were made
    /// there.
    pub(crate) fn withdraw_from(
        &mut self,
        peer: &str,
        username: &str,
        theirs: &[(String, String)],
    ) -> Vec<Change> {
        let mut owed = Vec::new();
        let mut untold: Vec<(String, Vec<(String, String)>)> = Vec::new();
        let mut settings = Vec::new();
        let mut others = false;
        for i in std::mem::take(&mut self.outbox) {
            let to = i.envelope.to.as_str();
            let id = i.envelope.msg_id.as_str();
            let device = theirs.iter().find(|(mailbox, _)| mailbox == to);
            // (From a build that did not note whom it is for: by the message it is, or is about.)
            let message = device.is_some() && self.message(peer, id).is_some();
            let about = i.about.as_deref();
            let changes = about.is_some_and(|id| device.is_some() && self.has_or_had(peer, id));
            if i.peer.as_deref() != Some(peer) && !message && !changes {
                self.outbox.push(i);
                continue;
            }
            others |= !(message || i.receipt || about.is_some() || i.setting.is_some());
            settings.extend(i.setting.clone());
            let Some(device) = device else {
                continue;
            };
            if message {
                owed.push(Owed {
                    msg_id: id.to_string(),
                    convo: peer.to_string(),
                    group: false,
                    mailbox: device.0.clone(),
                    key: device.1.clone(),
                    ours: false,
                    since: unix_now(),
                });
            } else if let Some(about) = about {
                match untold.iter_mut().find(|(id, _)| id == about) {
                    Some((_, devices)) if devices.contains(device) => {}
                    Some((_, devices)) => devices.push(device.clone()),
                    None => untold.push((about.to_string(), vec![device.clone()])),
                }
            }
        }
        self.owe(owed);
        self.take_back(peer, settings);
        // It may have been our picture: that goes again when they are not blocked any more. (Its
        // mark stays one of something sent: a picture taken away is told as well.)
        let mark = self.contacts.get_mut(username).filter(|_| others);
        if let Some(sent) = mark.and_then(|pin| pin.profile_sent.as_mut()) {
            *sent = "taken back".into();
        }
        let untold = untold.into_iter();
        untold
            .filter_map(|(id, devices)| self.untell(peer, username, &id, devices, theirs))
            .collect()
    }

    /// The last change of our message `msg_id` to `peer` did not go to `devices` of theirs after
    /// all: it is set aside for them.
    fn untell(
        &mut self,
        peer: &str,
        username: &str,
        msg_id: &str,
        devices: Vec<(String, String)>,
        theirs: &[(String, String)],
    ) -> Option<Change> {
        let now = unix_now();
        let of_it =
            |c: &&mut PendingChange| c.convo == peer && c.change.msg_id.as_deref() == Some(msg_id);
        if let Some(c) = self.changes.iter_mut().find(of_it) {
            c.sealed_for.retain(|to| !devices.contains(to));
            c.without.retain(|to| !devices.contains(to));
            c.without.extend(devices);
            c.aside.get_or_insert(now);
            return Some(c.change.clone());
        }
        let change = match self.is_gone(peer, msg_id, false) {
            true => Change::delete(msg_id),
            false => self.last_edit(peer, msg_id)?,
        };
        let told = theirs.iter().filter(|to| !devices.contains(to));
        self.queue_change(PendingChange {
            id: crate::random_msg_id(),
            convo: peer.to_string(),
            username: username.to_string(),
            change: change.clone(),
            sealed_for: told.cloned().collect(),
            without: devices,
            aside: Some(now),
        });
        Some(change)
    }

    /// The conversation with the contact `from` goes on under their key `to`, and with it what waits
    /// for them.
    pub(super) fn outbox_moves(&mut self, from: &str, to: &str) {
        let moved = |peer: &mut Option<String>| {
            if peer.as_deref() == Some(from) {
                *peer = Some(to.to_string());
            }
        };
        self.outbox.iter_mut().for_each(|i| moved(&mut i.peer));
        let out = self.receipts_out.iter_mut().map(|r| &mut r.receipt);
        for r in self.waiting_receipts.iter_mut().chain(out) {
            moved(&mut r.peer);
            moved(&mut r.read_from);
        }
        self.taken_back_moves(from, to);
        self.untold_moves(from, to);
    }

    /// Is `msg_id` a message of ours in the conversation with `peer`, or was it until it was
    /// deleted?
    fn has_or_had(&self, peer: &str, msg_id: &str) -> bool {
        self.message(peer, msg_id).is_some() || self.is_gone(peer, msg_id, false)
    }
}
