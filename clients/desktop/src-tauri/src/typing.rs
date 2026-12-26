//! Who is typing, as far as an inbound event says so.

use client_core::{History, InboundEvent};

/// What the page is told: somebody in this conversation is typing, or no longer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Typing {
    /// The peer (their account's key).
    pub(crate) peer: String,
    pub(crate) group: Option<String>,
    pub(crate) typing: bool,
    /// In a group: the member's name.
    pub(crate) who: Option<String>,
}

/// What `event`, applied to `history`, says about it: a typing signal, or a message — which
/// ends its sender's typing. (A text entered and sent in one go takes the place of the signal
/// that says so, and one that is lost would leave "typing…" beside the message.)
pub(crate) fn told_by(history: &History, event: &InboundEvent) -> Option<Typing> {
    let direct = |from: &str, typing| Typing {
        peer: history.attribute_device(from),
        group: None,
        typing,
        who: None,
    };
    // A group's thread says who is typing (many senders). No name in its roster: not a member,
    // and nothing they send is shown.
    let in_group = |from: &str, group: &str, typing| {
        let member = history.member_speaking(history.group(group)?, from)?;
        Some(Typing {
            who: Some(member.username.clone()),
            peer: member.identity_key.clone(),
            group: Some(group.to_string()),
            typing,
        })
    };
    match event {
        InboundEvent::Typing {
            sender_identity_key,
            typing,
        } => Some(direct(sender_identity_key, *typing)),
        InboundEvent::Message {
            sender_identity_key,
            ..
        }
        | InboundEvent::Attachment {
            sender_identity_key,
            ..
        } => Some(direct(sender_identity_key, false)),
        InboundEvent::GroupTyping {
            sender_identity_key,
            group_id,
            typing,
        } => in_group(sender_identity_key, group_id, *typing),
        InboundEvent::GroupMessage {
            sender_identity_key,
            group_id,
            ..
        }
        | InboundEvent::GroupAttachment {
            sender_identity_key,
            group_id,
            ..
        } => in_group(sender_identity_key, group_id, false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::group_test_mesh::group;

    #[test]
    fn a_message_ends_its_senders_typing_and_nobody_elses() {
        let g = group(30);
        let mut h = History::new();
        h.adopt_group_epoch(&g.epoch);
        let member = h.group(&g.group_id).unwrap().members[0].clone();
        let text = |from: &str| InboundEvent::Message {
            sender_identity_key: from.into(),
            sender_username: "bob".into(),
            msg_id: "m".into(),
            body: "hi".into(),
            sent_at: 1,
            reply: None,
            expire_secs: None,
            forwarded: false,
            sticker: None,
        };
        let in_group = |from: &str| InboundEvent::GroupMessage {
            sender_identity_key: from.into(),
            group_id: g.group_id.clone(),
            msg_id: "m".into(),
            body: "hi".into(),
            sent_at: 1,
            expire_secs: None,
            reply: None,
            forwarded: false,
            after: None,
            epoch: None,
            sticker: None,
        };
        assert_eq!(
            told_by(&h, &text("bob-key")),
            Some(Typing {
                peer: "bob-key".into(),
                group: None,
                typing: false,
                who: None
            })
        );
        assert_eq!(
            told_by(&h, &in_group(&member.identity_key)),
            Some(Typing {
                peer: member.identity_key.clone(),
                group: Some(g.group_id.clone()),
                typing: false,
                who: Some(member.username)
            })
        );
        assert_eq!(told_by(&h, &in_group("not a member")), None);
    }
}
