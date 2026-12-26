//! Sealing a message that waits in the history (`history::unsent`).
//!
//! The one place such a message becomes envelopes, whatever it is — a text or an uploaded
//! attachment, to a contact or a group — and whether for the first time or for a device
//! that turned up while its other copies waited: every copy carries the same id, send time
//! and timer. No network: the rosters were fetched before ([`Client::fetch_routes`]) and the
//! sessions opened, so a shell seals under its lock and waits on the relay only without it.

use super::*;
use crate::history::{SealedCopies, Unsent};
use crate::sticker::Sticker;
use crate::ChatPayload;

/// What sealing a waiting message came to.
#[derive(Debug, Clone)]
pub struct SealedUnsent {
    /// The copies for every device it had none for (all of them, the first time).
    pub copies: SealedCopies,
    /// The mailboxes it has a copy for that are no longer a device of its recipient's, or
    /// of ours.
    pub gone: Vec<String>,
}

/// How many envelopes may wait for a device while what it is owed is sealed. (What is sealed is
/// written with the history each time, and a call must not find a long queue.)
pub const OWED_AT_ONCE: usize = 24;

/// One device to seal to: its mailbox and its identity key.
pub(super) type Target = (String, String);

/// Does a copy wait for what its device is owed of the conversation from before
/// ([`History::owed_before`])?
#[derive(Clone, Copy, PartialEq, Eq)]
enum InTurn {
    Yes,
    No,
}

impl Client {
    /// Seal `m` to every device in `routes` it has no copy for yet: the recipients', and our
    /// own others. The rosters are pinned against the live history first (fail-closed on a
    /// rollback). A device no session can be opened with, or that is still owed something older
    /// of the conversation, is left out and named ([`SealedCopies::owed`]); seals nothing if
    /// there is a session with none of a contact's, or with nobody's in a group.
    ///
    /// `peer_username` is the contact's name for a 1:1 message (unused for a group).
    pub fn seal_unsent(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        m: &Unsent,
        peer_username: &str,
    ) -> Result<SealedUnsent> {
        let (theirs, ours) = self.all_targets(routes, history)?;
        if !m.group {
            for of_one in &theirs {
                some_session(account, of_one)?;
            }
        }
        let mut theirs = theirs.concat();
        // Not for whoever came into the group since it was written.
        for key in &m.not_for {
            if let Some(Some((name, devices))) = routes.found(key) {
                let late = self.targets(name, devices)?;
                theirs.retain(|to| !late.contains(to));
            }
        }
        // (A member without keys is owed it: everybody else has it now.)
        some_session(account, &theirs)?;
        self.seal_to(
            account,
            history,
            m,
            peer_username,
            (theirs, ours),
            InTurn::Yes,
        )
    }

    /// The devices in `routes`, each recipient's and our own others, with the rosters pinned.
    pub(super) fn all_targets(
        &self,
        routes: &FanRoutes,
        history: &mut History,
    ) -> Result<(Vec<Vec<Target>>, Vec<Target>)> {
        routes.pin(history)?;
        let me = &routes.me.0;
        history.adopt_self(me);
        let theirs = routes.theirs.iter();
        let theirs = theirs.map(|(name, (devices, _))| self.targets(name, devices));
        let theirs: Vec<Vec<Target>> = theirs.collect::<Result<_>>()?;
        let my_device = history.self_device_id();
        let others = ResolvedDevices {
            devices: me
                .devices
                .iter()
                .filter(|d| d.device_id != my_device)
                .cloned()
                .collect(),
            ..me.clone()
        };
        let ours = self.targets(&routes.my_username, &others)?;
        Ok((theirs, ours))
    }

    /// Seal what devices in `routes` are owed in `convo` ([`crate::history::Owed`]) and can be
    /// sent by now, into the outbox — while no more than [`OWED_AT_ONCE`] wait for the device: the
    /// rest stays owed until those are in. What is owed to a device that is no longer there, and
    /// what is gone from the thread, is owed no more. True if the history changed: the caller
    /// writes it, and drains the outbox after that.
    ///
    /// `with_picture` puts a sticker's picture in the message ([`Unsent::picture`]). Without one
    /// it goes as the words that stand for it.
    pub fn seal_owed(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        convo: &str,
        peer_username: &str,
        with_picture: impl Fn(Unsent) -> Unsent,
    ) -> Result<bool> {
        let owed = history.owed_in(convo);
        if owed.is_empty() {
            return Ok(false);
        }
        let (theirs, ours) = self.all_targets(routes, history)?;
        let theirs = theirs.concat();
        let mut changed = false;
        for o in owed {
            if !o.ours && !o.group && history.peer_blocked(convo) {
                continue; // not while they are
            }
            let device: Target = (o.mailbox.clone(), o.key.clone());
            let there = if o.ours { &ours } else { &theirs }.contains(&device);
            if !there && !o.ours && routes.may_come_back() {
                continue; // it may be that member's: their devices are not known just now
            }
            let m = history.as_sent(&o, now()).filter(|_| there);
            if let Some(m) = m {
                if !account.ratchet_ref().has_session(&o.key)
                    || history.outbox_count(&o.mailbox) >= OWED_AT_ONCE
                {
                    continue;
                }
                let (to_them, to_us) = if o.ours {
                    (Vec::new(), vec![device])
                } else {
                    (vec![device], Vec::new())
                };
                let mut m = with_picture(m);
                if m.picture.is_none() {
                    m.sticker = None;
                }
                // (This is the oldest of what it is owed.)
                let to = (to_them, to_us);
                let new = self.seal_to(account, history, &m, peer_username, to, InTurn::No)?;
                let theirs = new.copies.theirs.into_iter().map(|(env, _)| env).collect();
                if o.group {
                    history.outbox_push(theirs, 0);
                } else {
                    history.outbox_push_to(convo, theirs);
                }
                history.outbox_push(new.copies.ours, 0);
            }
            history.no_longer_owed(&o.msg_id, &o.mailbox);
            changed = true;
        }
        Ok(changed)
    }

    /// [`seal_unsent`](Self::seal_unsent) on a relay without multi-device: one copy, to the
    /// contact's account mailbox, over the session there is.
    pub fn seal_unsent_single(
        &self,
        account: &mut Account,
        history: &mut History,
        m: &Unsent,
        contact: &Contact,
    ) -> Result<SealedUnsent> {
        let to = (contact.identity_hash.clone(), contact.identity_key.clone());
        some_session(account, std::slice::from_ref(&to))?;
        let to = (vec![to], Vec::new());
        self.seal_to(account, history, m, &contact.username, to, InTurn::No)
    }

    /// Does something sealed for one of `username`'s devices (as far as they are known here)
    /// still wait to be posted, or is being posted? What is sealed now and posted around it
    /// would get there first.
    pub fn sends_wait(&self, history: &History, username: &str) -> bool {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        let waits = |mailbox: &str| history.outbox_holds(mailbox) || self.mailbox_busy(mailbox);
        match history.pinned_roster(username) {
            Some(pin) => pin.devices.iter().any(|d| {
                self.device_mailbox_from_hash(&hash, &d.device_id)
                    .is_ok_and(|mailbox| waits(&mailbox))
            }),
            None => waits(&hash),
        }
    }

    pub(super) fn targets(&self, username: &str, devices: &ResolvedDevices) -> Result<Vec<Target>> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        devices
            .devices
            .iter()
            .map(|d| {
                let mailbox = self.device_mailbox_from_hash(&hash, &d.device_id)?;
                Ok((mailbox, d.identity_key.clone()))
            })
            .collect()
    }

    fn seal_to(
        &self,
        account: &mut Account,
        history: &History,
        m: &Unsent,
        peer_username: &str,
        (theirs, ours): (Vec<Target>, Vec<Target>),
        in_turn: InTurn,
    ) -> Result<SealedUnsent> {
        // A copy is for a device: the mailbox and the key it was sealed to. (An account's own
        // mailbox passes to another key when its primary device changes.)
        let none = (Vec::new(), Vec::new());
        let (has, has_own) = m.sealed.as_ref().map_or(none, |s| {
            let own = s.own.iter().map(|(to, _)| to.clone()).collect::<Vec<_>>();
            (s.devices.clone(), own)
        });
        let mut gone: Vec<String> = has
            .iter()
            .filter(|d| !theirs.contains(d))
            .map(|(to, _)| to.clone())
            .collect();
        gone.extend(
            has_own
                .iter()
                .filter(|to| !ours.iter().any(|(mine, _)| mine == *to))
                .cloned(),
        );
        let mut owed = Vec::new();
        let mut can_go = |(mailbox, key): &Target, ours: bool| {
            let behind = in_turn == InTurn::Yes && history.owed_before(&m.convo, &m.msg_id, key);
            let goes = account.ratchet_ref().has_session(key) && !behind;
            if !goes {
                owed.push(crate::history::Owed {
                    msg_id: m.msg_id.clone(),
                    convo: m.convo.clone(),
                    group: m.group,
                    mailbox: mailbox.clone(),
                    key: key.clone(),
                    ours,
                    since: now(),
                });
            }
            goes
        };
        let theirs: Vec<Target> = theirs
            .into_iter()
            .filter(|d| !has.contains(d) && can_go(d, false))
            .collect();
        let ours: Vec<Target> = ours
            .into_iter()
            .filter(|d| !has_own.contains(&d.0) && can_go(d, true))
            .collect();

        // What every copy carries: decided by the first sealing, the same ever after.
        let (sent_at, expire_secs, after) = match &m.sealed {
            Some(s) => (s.at, s.expire_secs, s.after.clone()),
            None if m.group => (
                now(),
                history.group_timer(&m.convo).unwrap_or(0),
                history.group_anchor_for(&m.convo, None),
            ),
            None => (
                now(),
                history.timer(&m.convo).unwrap_or(0),
                history.anchor_for(&m.convo, None),
            ),
        };
        if m.sticker.is_some() && m.picture.is_none() {
            return Err(ClientError::Protocol(
                "the sticker's picture is not on this device any more".into(),
            ));
        }
        let (payload, own) = payloads(m, account, peer_username, sent_at, expire_secs, &after);

        let mut copies = SealedCopies {
            sent_at,
            expire_secs,
            after,
            theirs: Vec::new(),
            ours: Vec::new(),
            owed,
        };
        for (mailbox, key) in &theirs {
            let env = seal_payload_to(account, mailbox, key, &payload, &m.msg_id)?;
            copies.theirs.push((env, key.clone()));
        }
        for (mailbox, key) in &ours {
            // A 1:1 message's copy to our own device names the message inside; its envelope has
            // an id of its own, which the recipient, who learns the message's, cannot use to
            // have the relay drop it as a repeat (see `prepare_fanout`). A group's copies are
            // known by the envelope's.
            let id = if m.group {
                m.msg_id.clone()
            } else {
                random_msg_id()
            };
            copies
                .ours
                .push(seal_payload_to(account, mailbox, key, &own, &id)?);
        }
        Ok(SealedUnsent { copies, gone })
    }
}

/// Is there a device among one account's that can be sealed for?
fn some_session(account: &Account, devices: &[Target]) -> Result<()> {
    let has = |(_, key): &Target| account.ratchet_ref().has_session(key);
    if devices.is_empty() || devices.iter().any(has) {
        return Ok(());
    }
    Err(ClientError::Protocol(
        "no session with any of their devices yet (their keys could not be fetched)".into(),
    ))
}

/// `m` as its recipients get it, and as our own other devices do.
pub(super) fn payloads(
    m: &Unsent,
    account: &Account,
    peer_username: &str,
    ts: u64,
    expire_secs: u64,
    after: &Option<String>,
) -> (ChatPayload, ChatPayload) {
    if m.group {
        let of = |after, epoch| group_payload(m, ts, expire_secs, after, epoch);
        return (of(None, None), of(after.clone(), m.epoch));
    }
    let expire_secs = Some(expire_secs);
    let fwd = m.forwarded;
    let (sticker, attachment) = carried(m, ts);
    let from = account.account_id().to_string();
    match attachment {
        Some(attachment) => (
            ChatPayload::File {
                attachment: attachment.clone(),
                from,
                expire_secs,
                fwd,
            },
            ChatPayload::SelfFile {
                peer_key: m.convo.clone(),
                peer_username: peer_username.to_string(),
                msg_id: m.msg_id.clone(),
                attachment,
                expire_secs,
                fwd,
                after: after.clone(),
            },
        ),
        None => (
            ChatPayload::Text {
                body: m.body.clone(),
                ts,
                from,
                reply: m.reply.clone(),
                expire_secs,
                fwd,
                sticker: sticker.clone(),
            },
            ChatPayload::SelfText {
                peer_key: m.convo.clone(),
                peer_username: peer_username.to_string(),
                msg_id: m.msg_id.clone(),
                body: m.body.clone(),
                ts,
                reply: m.reply.clone(),
                expire_secs,
                fwd,
                sticker,
                after: after.clone(),
            },
        ),
    }
}

/// The sticker, with its picture, and the attachment of `m`, sent at `ts`.
fn carried(m: &Unsent, ts: u64) -> (Option<Sticker>, Option<AttachmentRef>) {
    let picture = m.picture.as_deref().filter(|_| m.sticker.is_some());
    let attachment = m.attachment.clone().map(|mut a| {
        a.ts = ts;
        a
    });
    (picture.cloned(), attachment)
}

/// The message `m` to a group. `after` and `epoch`: for our own other devices only.
pub(super) fn group_payload(
    m: &Unsent,
    ts: u64,
    expire_secs: u64,
    after: Option<String>,
    epoch: Option<u64>,
) -> ChatPayload {
    let expire_secs = Some(expire_secs);
    let (sticker, attachment) = carried(m, ts);
    match attachment {
        Some(attachment) => ChatPayload::GroupFile {
            group_id: m.convo.clone(),
            attachment,
            ts,
            expire_secs,
            fwd: m.forwarded,
            after,
            epoch,
        },
        None => ChatPayload::GroupText {
            group_id: m.convo.clone(),
            body: m.body.clone(),
            ts,
            expire_secs,
            reply: m.reply.clone(),
            fwd: m.forwarded,
            sticker,
            after,
            epoch,
        },
    }
}
