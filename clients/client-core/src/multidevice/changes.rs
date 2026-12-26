//! An edit or a deletion of a 1:1 message goes to every device that has the message: the
//! contact's, and our own others (see `history::changes`).
//!
//! In two steps, because it must neither wait for the network nor miss a device. What is known
//! here is told at once ([`Client::say_change`]): sealed for each device there is a session
//! with, behind whatever else waits for it in the durable outbox. The relay is then asked for
//! the devices there are now, and the rest is sealed for those ([`Client::complete_change`]) —
//! one linked since the message was sent has it from the history it took over.

use super::*;
use crate::history::{As, Change, PendingChange};

/// One device to seal to: its mailbox and its identity key.
type Target = (String, String);

/// How many envelopes may wait for a device before a change is only noted for it. (Whoever deletes
/// one message after the other with no network has one for each and every device.)
const CHANGES_AT_ONCE: usize = 64;

/// What a change is to the contact's devices, and to our own.
struct Told {
    theirs: ChatPayload,
    ours: ChatPayload,
}

impl Told {
    fn of(change: &Change, convo: &str, from: &str) -> Self {
        let from = from.to_string();
        let theirs = match (&change.msg_id, &change.body) {
            (Some(id), Some(body)) => ChatPayload::Edit {
                msg_id: id.clone(),
                body: body.clone(),
                from,
                at: change.at,
            },
            (Some(id), None) => ChatPayload::DeleteMsg {
                msg_id: id.clone(),
                from,
            },
            (None, _) => ChatPayload::DeleteChat {
                from,
                upto: change.upto.clone(),
            },
        };
        Self {
            theirs,
            ours: ChatPayload::SelfChange {
                peer_key: convo.to_string(),
                change: change.clone(),
                theirs: false,
            },
        }
    }
}

impl Client {
    /// Tell everyone who has it of a change made here to the conversation with `contact` (the
    /// caller makes it in its own history). Network-free: goes into the outbox for every device
    /// there is a session with. The caller writes the account and the history; with
    /// `complete`, the change stays recorded until [`complete_change`](Self::complete_change)
    /// has seen to the devices not known here. (Without: a relay that does not know of devices.)
    /// Returns for how many devices it was sealed.
    pub fn say_change(
        &self,
        account: &mut Account,
        history: &mut History,
        contact: &Contact,
        change: Change,
        complete: bool,
    ) -> Result<usize> {
        let convo = contact.identity_key.as_str();
        let theirs = match history.peer_blocked(convo) {
            true => Vec::new(),
            false => self.known_devices(history, &contact.username, convo)?,
        };
        let ours = self.own_others(account, history)?;
        // (Only noted for a device that enough waits for: it is told once that is in.)
        let mut without = Vec::new();
        let (mut theirs, mut ours) = (theirs, ours);
        if complete {
            let mut has_room = |to: &Target| {
                let room = history.outbox_count(&to.0) < CHANGES_AT_ONCE;
                without.extend((!room).then(|| to.clone()));
                room
            };
            theirs.retain(&mut has_room);
            ours.retain(&mut has_room);
        }
        let sealed_for = self.seal_change(account, history, &change, convo, theirs, ours)?;
        let known = sealed_for.len();
        if complete {
            history.queue_change(PendingChange {
                id: random_msg_id(),
                convo: convo.to_string(),
                username: contact.username.clone(),
                change,
                sealed_for,
                without,
                aside: None,
            });
        }
        Ok(known)
    }

    /// The contact `username`, whose conversation is `convo`, is blocked: nothing that waits for
    /// their devices goes any more. (What they get as a member of a group is the group's. A
    /// message that waits to go out is for the shell to fail first:
    /// [`History::fail_unsent`].) The caller writes the history. Returns the edits and deletions
    /// that did not reach all of their devices: they are told those if they are unblocked.
    pub fn stop_sending_to(
        &self,
        history: &mut History,
        username: &str,
        convo: &str,
    ) -> Result<Vec<Change>> {
        let theirs = self.known_devices(history, username, convo)?;
        history.drop_receipts_for(convo);
        Ok(history.withdraw_from(convo, username, &theirs))
    }

    /// The devices of the contact `username` as far as they are known here. (A pin that has moved
    /// to another key is not whom the conversation `convo` is with: that is the one device that
    /// has the conversation's key, where it reads now.)
    pub(super) fn known_devices(
        &self,
        history: &History,
        username: &str,
        convo: &str,
    ) -> Result<Vec<Target>> {
        match history.pinned_roster(username) {
            Some(pin) if pin.primary_key == convo => self.mailboxes(username, &pin.devices),
            _ => {
                let device = history.device_contact(username, convo);
                Ok(vec![(device.identity_hash, device.identity_key)])
            }
        }
    }

    /// The devices of `c`'s contact and our own as the relay has them now (`routes`, just
    /// fetched): seal `c` for those it has not been, into the outbox. Returns how many of them it
    /// could not be sealed for: there is no session with them (their keys are not at the relay),
    /// or enough waits for them already; with none, `c` is done and off the list. (One set aside
    /// may be one of many a device missed: they go as what it is owed does, no more than
    /// [`OWED_AT_ONCE`] at a time.) A contact whose key is another one by
    /// now is told nothing more: what was said to the old one is all there is to say. One who is
    /// blocked is told nothing now, and counted among those it could not be sealed for. The
    /// caller writes the account and the history.
    pub fn complete_change(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        c: &PendingChange,
    ) -> Result<usize> {
        let mut theirs = Vec::new();
        for (name, (devices, _)) in &routes.theirs {
            if *name == c.username && devices.primary_key == c.convo {
                theirs.extend(self.mailboxes(name, &devices.devices)?);
            }
        }
        let mut ours = self.others_of(history, &routes.my_username, &routes.me.0.devices)?;
        theirs.retain(|to| !c.sealed_for.contains(to));
        ours.retain(|to| !c.sealed_for.contains(to));
        let mut without: Vec<Target> = theirs.iter().chain(&ours).cloned().collect();
        if history.peer_blocked(&c.convo) {
            theirs.clear();
        }
        let at_once = c.aside.map_or(CHANGES_AT_ONCE, |_| OWED_AT_ONCE);
        let room = |to: &Target| history.outbox_count(&to.0) < at_once;
        theirs.retain(room);
        ours.retain(room);
        let sealed_for = self.seal_change(account, history, &c.change, &c.convo, theirs, ours)?;
        without.retain(|to| !sealed_for.contains(to));
        let left = without.len();
        if left == 0 {
            history.change_done(&c.id);
        } else {
            history.change_sealed_for(&c.id, sealed_for, without);
        }
        Ok(left)
    }

    /// Seal `change` for those of these devices there is a session with, into the outbox: whom it
    /// was sealed for.
    fn seal_change(
        &self,
        account: &mut Account,
        history: &mut History,
        change: &Change,
        convo: &str,
        theirs: Vec<Target>,
        ours: Vec<Target>,
    ) -> Result<Vec<Target>> {
        let told = Told::of(change, convo, account.account_id());
        let about = change.msg_id.as_deref();
        let to_them = As {
            about,
            peer: Some(convo),
            ..As::default()
        };
        let (envelopes, mut sealed_for) = seal_for_known(account, theirs, &told.theirs)?;
        history.outbox_push_as(envelopes, 0, to_them);
        let (envelopes, to) = seal_for_known(account, ours, &told.ours)?;
        history.outbox_push_about(envelopes, 0, about);
        sealed_for.extend(to);
        Ok(sealed_for)
    }

    /// The primary device's part for a contact whose client sends its edits and deletions to
    /// this device only: pass one on to our others. Nothing for one that says it has told every
    /// device (`sender_username`). Network-free, as
    /// [`forward_inbound`](Self::forward_inbound), whose part this is.
    pub(super) fn forward_change(
        &self,
        account: &mut Account,
        history: &History,
        event: &InboundEvent,
    ) -> Result<Vec<Envelope>> {
        let convo = history.attribute_device(event.sender_identity_key());
        let change = match event {
            InboundEvent::MessageEdited {
                sender_username,
                msg_id,
                body,
                ..
            } if sender_username.is_empty() => Change::edit(msg_id, body),
            InboundEvent::MessageDeleted {
                sender_username,
                msg_id,
                ..
            } if sender_username.is_empty() => Change::delete(msg_id),
            InboundEvent::ChatDeleted {
                sender_username,
                upto,
                ..
            } if sender_username.is_empty() => Change::delete_conversation(upto.clone()),
            _ => return Ok(Vec::new()),
        };
        let payload = ChatPayload::SelfChange {
            peer_key: convo,
            change,
            theirs: true,
        };
        let ours = self.own_others(account, history)?;
        Ok(seal_for_known(account, ours, &payload)?.0)
    }

    /// Tell one contact — every device of theirs there is a session with — that our username
    /// changed. The caller loops its address book. Recipients apply it only under their
    /// shadowing guard ([`History::rename_contact`]). Sealed only: the caller puts the copies into
    /// the outbox and writes the account and the history before they are posted.
    pub fn seal_rename(
        &self,
        account: &mut Account,
        history: &History,
        contact: &Contact,
        new_username: &str,
    ) -> Result<Vec<Envelope>> {
        let payload = ChatPayload::Rename {
            new_username: new_username.to_string(),
        };
        self.seal_for_contact(account, history, contact, &payload)
    }

    /// Tell one contact, as [`seal_rename`](Self::seal_rename), that our list of devices has the
    /// number `seq` now, and a device less on it.
    pub fn seal_devices_changed(
        &self,
        account: &mut Account,
        history: &History,
        contact: &Contact,
        seq: u64,
    ) -> Result<Vec<Envelope>> {
        let payload = ChatPayload::DevicesChanged { seq };
        self.seal_for_contact(account, history, contact, &payload)
    }

    /// Tell one contact, as [`seal_rename`](Self::seal_rename), that our profile picture changed
    /// (`None` clears it). Recipients bound + format-check the value.
    pub fn seal_profile(
        &self,
        account: &mut Account,
        history: &History,
        contact: &Contact,
        avatar: Option<String>,
    ) -> Result<Vec<Envelope>> {
        self.seal_for_contact(account, history, contact, &ChatPayload::Profile { avatar })
    }

    fn seal_for_contact(
        &self,
        account: &mut Account,
        history: &History,
        contact: &Contact,
        payload: &ChatPayload,
    ) -> Result<Vec<Envelope>> {
        self.prepare_ephemeral_fanout(
            account,
            history,
            &contact.username,
            &contact.identity_key,
            payload,
        )
    }

    /// Our own other devices, as last seen in our roster.
    pub(super) fn own_others(&self, account: &Account, history: &History) -> Result<Vec<Target>> {
        let me = account.account_id();
        let Some(pin) = history.pinned_roster(me) else {
            return Ok(Vec::new());
        };
        self.others_of(history, me, &pin.devices)
    }

    pub(super) fn others_of(
        &self,
        history: &History,
        me: &str,
        devices: &[RosterDevice],
    ) -> Result<Vec<Target>> {
        let mine = self.device_mailbox(me, &history.self_device_id())?;
        let mut others = self.mailboxes(me, devices)?;
        others.retain(|(mailbox, _)| *mailbox != mine);
        Ok(others)
    }

    pub(super) fn mailboxes(
        &self,
        username: &str,
        devices: &[RosterDevice],
    ) -> Result<Vec<Target>> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        devices
            .iter()
            .map(|d| {
                let mailbox = self.device_mailbox_from_hash(&hash, &d.device_id)?;
                Ok((mailbox, d.identity_key.clone()))
            })
            .collect()
    }
}

/// Seal `payload` for those of `targets` there is a session with, each copy under an id of its
/// own: the envelopes, and whom they are for.
fn seal_for_known(
    account: &mut Account,
    targets: Vec<Target>,
    payload: &ChatPayload,
) -> Result<(Vec<Envelope>, Vec<Target>)> {
    let mut envelopes = Vec::new();
    let mut sealed_for = Vec::new();
    for to in targets {
        if account.ratchet_ref().has_session(&to.1) {
            let id = random_msg_id();
            envelopes.push(seal_payload_to(account, &to.0, &to.1, payload, &id)?);
            sealed_for.push(to);
        }
    }
    Ok((envelopes, sealed_for))
}
