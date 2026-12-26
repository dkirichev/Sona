//! An event as the payload it came in: how one that has to wait is kept (`history::waiting`).
//! The payload is what the wire has, so it can be written, and it reads as itself in every
//! version that knows its kind; [`ChatPayload::into_event`] makes the event of it again.

use super::ChatPayload;
use crate::*;

impl ChatPayload {
    /// The payload of `event`, if it is of a kind that waits for a name to be looked up: what
    /// says whose device sent it ([`InboundEvent::attribution_claim`]), and what only our own
    /// devices send. Not the picture of a sticker, which is a file of its own.
    ///
    /// (No field is passed over: one that is new must be kept too, or be said here not to be.)
    pub(crate) fn of_waiting(event: &InboundEvent) -> Option<ChatPayload> {
        Some(match event.clone() {
            InboundEvent::Message {
                sender_identity_key: _,
                sender_username,
                msg_id: _, // the envelope's: kept beside it
                body,
                sent_at,
                reply,
                expire_secs,
                forwarded,
                sticker: _,
            } => ChatPayload::Text {
                body,
                ts: sent_at,
                from: sender_username,
                reply,
                expire_secs,
                fwd: forwarded,
                sticker: None,
            },
            InboundEvent::Attachment {
                sender_identity_key: _,
                sender_username,
                msg_id: _, // as above
                attachment,
                sent_at: _, // the attachment's own
                expire_secs,
                forwarded,
            } => ChatPayload::File {
                attachment,
                from: sender_username,
                expire_secs,
                fwd: forwarded,
            },
            InboundEvent::Knock {
                sender_identity_key: _,
                sender_username,
            } => ChatPayload::Knock {
                from: sender_username,
            },
            InboundEvent::TimerUpdate {
                sender_identity_key: _,
                sender_username,
                disappearing_secs,
                at,
            } => ChatPayload::Timer {
                secs: disappearing_secs,
                at,
                from: sender_username,
            },
            InboundEvent::MessageEdited {
                sender_identity_key: _,
                sender_username,
                msg_id,
                body,
                at,
            } => ChatPayload::Edit {
                msg_id,
                body,
                from: sender_username,
                at,
            },
            InboundEvent::MessageDeleted {
                sender_identity_key: _,
                sender_username,
                msg_id,
            } => ChatPayload::DeleteMsg {
                msg_id,
                from: sender_username,
            },
            InboundEvent::ChatDeleted {
                sender_identity_key: _,
                sender_username,
                upto,
            } => ChatPayload::DeleteChat {
                from: sender_username,
                upto,
            },
            InboundEvent::SelfSentText {
                sender_identity_key: _,
                peer_key,
                peer_username,
                msg_id,
                body,
                sent_at,
                reply,
                expire_secs,
                forwarded,
                sticker: _,
                after,
            } => ChatPayload::SelfText {
                peer_key,
                peer_username,
                msg_id,
                body,
                ts: sent_at,
                reply,
                expire_secs,
                fwd: forwarded,
                sticker: None,
                after,
            },
            InboundEvent::SelfSentFile {
                sender_identity_key: _,
                peer_key,
                peer_username,
                msg_id,
                attachment,
                expire_secs,
                forwarded,
                after,
            } => ChatPayload::SelfFile {
                peer_key,
                peer_username,
                msg_id,
                attachment,
                expire_secs,
                fwd: forwarded,
                after,
            },
            InboundEvent::SelfChanged {
                sender_identity_key: _,
                peer_key,
                change,
                theirs,
            } => ChatPayload::SelfChange {
                peer_key,
                change,
                theirs,
            },
            InboundEvent::SelfReadSeen {
                sender_identity_key: _,
                peer_key,
                ids,
            } => ChatPayload::SelfSeen { peer_key, ids },
            InboundEvent::SelfReaction {
                sender_identity_key: _,
                peer_key,
                target_msg_id,
                emoji,
                add,
            } => ChatPayload::SelfReaction {
                peer_key,
                target_msg_id,
                emoji,
                add,
            },
            InboundEvent::SelfTimerUpdate {
                sender_identity_key: _,
                peer_key,
                disappearing_secs,
                set,
            } => ChatPayload::SelfTimer {
                peer_key,
                secs: disappearing_secs,
                set,
            },
            InboundEvent::SelfMessagePinned {
                sender_identity_key: _,
                peer_key,
                msg_id,
                pin,
            } => ChatPayload::SelfPinMsg {
                peer_key,
                msg_id,
                pin,
            },
            InboundEvent::SelfProfileUpdate {
                sender_identity_key: _,
                avatar,
                set,
            } => ChatPayload::SelfProfile { avatar, set },
            InboundEvent::SelfNews {
                sender_identity_key: _,
                news,
            } => ChatPayload::SelfNews(news),
            InboundEvent::ForwardedIncoming {
                sender_identity_key: _,
                from_key,
                from_username,
                msg_id,
                body,
                sent_at,
                reply,
                attachment,
                expire_secs,
                sticker: _,
            } => ChatPayload::ForwardIncoming {
                from_key,
                from_username,
                msg_id,
                body,
                ts: sent_at,
                reply,
                attachment,
                expire_secs,
                sticker: None,
            },
            InboundEvent::SelfCallTerminalV2 {
                sender_identity_key: _,
                call_instance_id,
                offer_id,
                reason,
                actor_device_id,
                expires_at,
            } => ChatPayload::SelfCallTerminalV2 {
                call_instance_id,
                offer_id,
                reason,
                actor_device_id,
                expires_at,
            },
            InboundEvent::CallOfferedV2 {
                sender_identity_key: _,
                sender_username,
                call_instance_id,
                offer_id,
                call_id,
                key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                caller_device_id,
                reply_to_mailbox,
                caps,
                resume_of,
            } => ChatPayload::CallOfferV2 {
                call_instance_id,
                offer_id,
                call_id,
                key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                from: sender_username,
                caller_device_id,
                reply_to_mailbox,
                caps,
                resume_of,
            },
            InboundEvent::CallTerminalV2 {
                sender_identity_key: _,
                sender_username,
                call_instance_id,
                offer_id,
                reason,
                actor_device_id,
                expires_at,
            } => ChatPayload::CallTerminalV2 {
                call_instance_id,
                offer_id,
                reason,
                from: sender_username,
                actor_device_id,
                expires_at,
            },
            InboundEvent::GroupCallOfferedV2 {
                sender_identity_key: _,
                sender_username,
                group_id,
                call_instance_id,
                ring_id,
                offer_id,
                call_id,
                key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                caller_device_id,
                coordinator_username,
                coordinator_identity_key,
                coordinator_device_id,
                coordinator_reply_to_mailbox,
                resume,
                caps,
            } => ChatPayload::GroupCallOfferV2 {
                group_id,
                call_instance_id,
                ring_id,
                offer_id,
                call_id,
                key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                from: sender_username,
                caller_device_id,
                coordinator_username,
                coordinator_identity_key,
                coordinator_device_id,
                coordinator_reply_to_mailbox,
                resume,
                caps,
            },
            InboundEvent::GroupCallTerminalV2 {
                sender_identity_key: _,
                group_id,
                call_instance_id,
                ring_id,
                reason,
                actor_device_id,
                coordinator_username,
                coordinator_identity_key,
                coordinator_device_id,
                expires_at,
                moved_to,
            } => ChatPayload::GroupCallTerminalV2 {
                group_id,
                call_instance_id,
                ring_id,
                reason,
                actor_device_id,
                coordinator_username,
                coordinator_identity_key,
                coordinator_device_id,
                expires_at,
                moved_to,
            },
            _ => return None,
        })
    }

    /// Does this carry the key of a call's room? That never goes to the disk.
    pub(crate) fn has_a_rooms_key(&self) -> bool {
        matches!(
            self,
            ChatPayload::CallOfferV2 { .. } | ChatPayload::GroupCallOfferV2 { .. }
        )
    }
}
