//! What a `sync` tells the page is new: some conversations and nothing else, or anything.
//!
//! The page answers a `sync` by asking for the open thread and drawing what changed in it. Most of
//! what comes in is about one conversation, and it is seldom the open one: named here, the others
//! cost the open thread nothing. Whatever is not known to stay within its conversation — a new
//! contact, another name, a group's members, a request — names none, and the page looks at
//! everything as it always did.

use std::collections::BTreeSet;

use client_core::{History, InboundEvent};

use crate::eng;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum News {
    /// These changed (or none did), and nothing beside them.
    In(BTreeSet<String>),
    Anything,
}

impl Default for News {
    fn default() -> Self {
        Self::In(BTreeSet::new())
    }
}

impl News {
    pub(crate) fn of(convo: &str) -> Self {
        Self::In(BTreeSet::from([convo.to_string()]))
    }

    pub(crate) fn add(&mut self, more: Self) {
        match (&mut *self, more) {
            (Self::In(these), Self::In(those)) => these.extend(those),
            _ => *self = Self::Anything,
        }
    }

    /// Tell the page.
    pub(crate) fn tell(&self) {
        match self {
            Self::In(none) if none.is_empty() => {}
            Self::In(convos) => eng().emit("sync", serde_json::json!({ "convos": convos })),
            Self::Anything => eng().emit("sync", ()),
        }
    }

    /// What `event` will change, by `history` as it is before that.
    pub(crate) fn from_event(history: &History, event: &InboundEvent) -> Self {
        // The conversation with a contact, if that is what they are, and go by that name here.
        let contact = |convo: &str, claimed: Option<&str>| {
            let known = history.username_for_peer(convo)?;
            let same = claimed.is_none_or(|name| name.is_empty() || name == known);
            same.then(|| Self::of(convo))
        };
        let from = |device: &str, claimed: Option<&str>| {
            contact(&history.attribute_device(device), claimed)
        };
        // (Of a device that speaks for no member it is kept aside, or dropped.)
        let member = |device: &str, group: &str| {
            history.member_speaking(history.group(group)?, device)?;
            Some(Self::of(group))
        };
        let own = |device: &str, peer: &str, name: Option<&str>| {
            let ours = history.is_own_device(device);
            ours.then(|| contact(peer, name)).flatten()
        };
        match event {
            // The page is told of who types by an event of its own; a tree head shows nowhere.
            InboundEvent::Typing { .. }
            | InboundEvent::GroupTyping { .. }
            | InboundEvent::PeerHead { .. } => Some(Self::default()),
            InboundEvent::Message {
                sender_identity_key: device,
                sender_username: name,
                ..
            }
            | InboundEvent::Attachment {
                sender_identity_key: device,
                sender_username: name,
                ..
            }
            | InboundEvent::MessageEdited {
                sender_identity_key: device,
                sender_username: name,
                ..
            }
            | InboundEvent::MessageDeleted {
                sender_identity_key: device,
                sender_username: name,
                ..
            } => from(device, Some(name)),
            InboundEvent::Receipt {
                sender_identity_key: device,
                ..
            }
            | InboundEvent::Reaction {
                sender_identity_key: device,
                ..
            } => from(device, None),
            InboundEvent::GroupMessage {
                sender_identity_key: device,
                group_id,
                ..
            }
            | InboundEvent::GroupAttachment {
                sender_identity_key: device,
                group_id,
                ..
            }
            | InboundEvent::GroupMessageEdited {
                sender_identity_key: device,
                group_id,
                ..
            }
            | InboundEvent::GroupMessageDeleted {
                sender_identity_key: device,
                group_id,
                ..
            }
            | InboundEvent::GroupReaction {
                sender_identity_key: device,
                group_id,
                ..
            } => member(device, group_id),
            InboundEvent::SelfSentText {
                sender_identity_key: device,
                peer_key,
                peer_username: name,
                ..
            }
            | InboundEvent::SelfSentFile {
                sender_identity_key: device,
                peer_key,
                peer_username: name,
                ..
            } => own(device, peer_key, Some(name)),
            InboundEvent::SelfReadSeen {
                sender_identity_key: device,
                peer_key,
                ..
            } => own(device, peer_key, None).or_else(|| {
                let ours = history.is_own_device(device) && history.group(peer_key).is_some();
                ours.then(|| Self::of(peer_key))
            }),
            // (What arrived, and nothing else: that comes after nearly every message we send.)
            InboundEvent::SelfNews {
                sender_identity_key: device,
                news,
            } if news.only_arrived() => {
                let mut its = Some(Self::default());
                for one in &news.delivered {
                    match (&mut its, own(device, &one.convo, None)) {
                        (Some(its), Some(more)) => its.add(more),
                        _ => its = None,
                    }
                }
                its
            }
            _ => None,
        }
        .unwrap_or(Self::Anything)
    }
}

#[cfg(test)]
#[path = "news_tests.rs"]
mod tests;
