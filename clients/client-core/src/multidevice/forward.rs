//! The primary device's part for the account's others: what came in is passed on to them.

use std::sync::Arc;

use super::*;
use crate::history::Forward;
use crate::sticker::{Sticker, StickerRef};

/// How many envelopes may wait for one of our devices before more is passed on to it.
const FORWARDS_AT_ONCE: usize = OWED_AT_ONCE;

/// `event` as it is passed on, if it is a 1:1 message: under its own id.
fn passed_on(event: &InboundEvent) -> Option<(ChatPayload, String)> {
    let (from_key, from_username, msg_id, body, ts, reply, attachment, expire_secs, sticker) =
        match event {
            InboundEvent::Message {
                sender_identity_key,
                sender_username,
                msg_id,
                body,
                sent_at,
                reply,
                expire_secs,
                sticker,
                ..
            } => (
                sender_identity_key.clone(),
                sender_username.clone(),
                msg_id.clone(),
                body.clone(),
                *sent_at,
                reply.clone(),
                None,
                *expire_secs,
                sticker.clone(),
            ),
            InboundEvent::Attachment {
                sender_identity_key,
                sender_username,
                msg_id,
                attachment,
                sent_at,
                expire_secs,
                ..
            } => (
                sender_identity_key.clone(),
                sender_username.clone(),
                msg_id.clone(),
                attachment.filename.clone(),
                *sent_at,
                None,
                Some(attachment.clone()),
                *expire_secs,
                None,
            ),
            _ => return None,
        };
    let payload = ChatPayload::ForwardIncoming {
        from_key,
        from_username,
        msg_id: msg_id.clone(),
        body,
        ts,
        reply,
        attachment,
        expire_secs,
        sticker,
    };
    Some((payload, msg_id))
}

impl Client {
    /// **Network-free** forward for a shell's delivery loop: the primary re-encrypts a 1:1
    /// message (or an edit or deletion told to it alone) to each of our linked devices it
    /// already shares a session with, into the outbox. While enough waits for a device there, a
    /// message is only put down to be passed on ([`forward_waiting`](Self::forward_waiting)).
    /// Nothing on a linked device, or for a message that was deleted here before it came. True if
    /// something was queued: the caller writes the history, and drains the outbox after that.
    pub fn forward_inbound(
        &self,
        account: &mut Account,
        history: &mut History,
        event: &InboundEvent,
    ) -> Result<bool> {
        if !history.is_primary_device() || history.brings_back_gone(event) {
            return Ok(false);
        }
        let Some((payload, msg_id)) = passed_on(event) else {
            let copies = self.forward_change(account, history, event)?;
            let some = !copies.is_empty();
            history.outbox_push(copies, 0);
            return Ok(some);
        };
        let name = match &payload {
            ChatPayload::ForwardIncoming { from_username, .. } => from_username.clone(),
            _ => String::new(),
        };
        let from = (event.sender_identity_key(), name.as_str());
        let mut some = false;
        for device in self.own_others(account, history)? {
            if !account.ratchet_ref().has_session(&device.1) {
                continue;
            }
            if history.forwards_wait(&device.0)
                || history.outbox_count(&device.0) >= FORWARDS_AT_ONCE
            {
                history.forward_later(from, &msg_id, &device);
                continue;
            }
            let copy = seal_payload_to(account, &device.0, &device.1, &payload, &msg_id)?;
            history.outbox_push(vec![copy], 0);
            some = true;
        }
        Ok(some)
    }

    /// Seal the next of what waits to be passed on to our device at `mailbox`
    /// ([`History::forwards_due`]) into the outbox, each message as it reads now, with its
    /// sticker's picture if `picture` still has it. True if something was: the caller writes the
    /// history before it posts.
    pub fn forward_waiting(
        &self,
        account: &mut Account,
        history: &mut History,
        mailbox: &str,
        picture: impl Fn(&StickerRef) -> Option<Arc<Sticker>>,
    ) -> Result<bool> {
        let ours = self.own_others(account, history)?;
        let mut some = false;
        while history.outbox_count(mailbox) < FORWARDS_AT_ONCE {
            let next = history.take_forwards(mailbox, 1).pop();
            let Some(f) = next else {
                break;
            };
            let device = (f.mailbox.clone(), f.key.clone());
            if !ours.contains(&device) || !account.ratchet_ref().has_session(&f.key) {
                continue; // no device of ours any more
            }
            let Some(payload) = waiting_payload(history, &f, &picture) else {
                continue; // the message is gone
            };
            let copy = seal_payload_to(account, &f.mailbox, &f.key, &payload, &f.msg_id)?;
            history.outbox_push(vec![copy], 0);
            some = true;
        }
        Ok(some)
    }
}

/// A message in its thread, as it is passed on.
fn waiting_payload(
    history: &History,
    f: &Forward,
    picture: impl Fn(&StickerRef) -> Option<Arc<Sticker>>,
) -> Option<ChatPayload> {
    let m = history.message(&f.convo, &f.msg_id)?;
    Some(ChatPayload::ForwardIncoming {
        from_key: f.from_key.clone(),
        from_username: f.from_username.clone(),
        msg_id: m.msg_id.clone(),
        body: m.body.clone(),
        ts: m.sent_at,
        reply: m.reply.clone(),
        attachment: m.attachment.clone(),
        expire_secs: Some(m.delete_at.map_or(0, |at| at.saturating_sub(m.sent_at))),
        sticker: m.sticker.as_ref().and_then(picture).map(|p| (*p).clone()),
    })
}
