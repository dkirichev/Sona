//! Sealing a message that waits in the history (`history::unsent`).
//!
//! The one place such a message becomes envelopes, whatever it is — a text or an uploaded
//! attachment, to a contact or a group — and whether for the first time or for a device
//! that turned up while its other copies waited: every copy carries the same id, send time
//! and timer. No network: the rosters were fetched before ([`Client::fetch_routes`]) and the
//! sessions opened, so a shell seals under its lock and waits on the relay only without it.

use super::*;
use crate::history::{SealedCopies, Unsent};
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

/// One device to seal to: its mailbox and its identity key.
type Target = (String, String);

impl Client {
    /// Seal `m` to every device in `routes` it has no copy for yet: the recipients', and our
    /// own others. The rosters are pinned against the live history first (fail-closed on a
    /// rollback). Seals nothing unless every device has a session.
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
        routes.pin(history)?;
        let me = &routes.me.0;
        history.set_self_primary_key(&me.primary_key);
        let mut theirs: Vec<Target> = Vec::new();
        for (name, (devices, _)) in &routes.theirs {
            theirs.extend(self.targets(name, devices)?);
        }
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
        self.seal_to(account, history, m, peer_username, theirs, ours)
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
        self.seal_to(account, history, m, &contact.username, vec![to], Vec::new())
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

    fn targets(&self, username: &str, devices: &ResolvedDevices) -> Result<Vec<Target>> {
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
        theirs: Vec<Target>,
        ours: Vec<Target>,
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
        let theirs: Vec<Target> = theirs.into_iter().filter(|d| !has.contains(d)).collect();
        let ours: Vec<Target> = ours
            .into_iter()
            .filter(|(to, _)| !has_own.contains(to))
            .collect();
        if theirs
            .iter()
            .chain(&ours)
            .any(|(_, key)| !account.ratchet_ref().has_session(key))
        {
            return Err(ClientError::Protocol(
                "no session with one of the devices yet (its keys could not be fetched)".into(),
            ));
        }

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
        let (payload, own) = payloads(m, account, peer_username, sent_at, expire_secs, &after);

        let mut copies = SealedCopies {
            sent_at,
            expire_secs,
            after,
            theirs: Vec::new(),
            ours: Vec::new(),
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

/// `m` as its recipients get it, and as our own other devices do.
fn payloads(
    m: &Unsent,
    account: &Account,
    peer_username: &str,
    ts: u64,
    expire_secs: u64,
    after: &Option<String>,
) -> (ChatPayload, ChatPayload) {
    let expire_secs = Some(expire_secs);
    let fwd = m.forwarded;
    let attachment = m.attachment.clone().map(|mut a| {
        a.ts = ts;
        a
    });
    if m.group {
        let of = |after: Option<String>| match &attachment {
            Some(a) => ChatPayload::GroupFile {
                group_id: m.convo.clone(),
                attachment: a.clone(),
                ts,
                expire_secs,
                fwd,
                after,
            },
            None => ChatPayload::GroupText {
                group_id: m.convo.clone(),
                body: m.body.clone(),
                ts,
                expire_secs,
                reply: m.reply.clone(),
                fwd,
                after,
            },
        };
        return (of(None), of(after.clone()));
    }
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
                after: after.clone(),
            },
        ),
    }
}
