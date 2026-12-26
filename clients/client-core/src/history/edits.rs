//! Which of two edits of one message counts.
//!
//! A message can be edited on two devices of the account that wrote it, neither of which has
//! heard of the other's edit. The two reach every device — each other, and everyone the message
//! went to — in whatever order the network has them, and all are to end with the same words. So
//! an edit says when it was made ([`EditedAt`]), and the later one stays, whichever arrives last.
//!
//! Clocks of two devices differ. An edit made with another one in view is always the later of the
//! two ([`StoredMessage::next_edit`]); only between two that did not know of each other do the
//! clocks decide, and at the same moment the device's key. That is an order, not the truth, and
//! an order is all it takes.
//!
//! An edit without a time (from v0.1.74 and before) counts as it always did: it replaces what is
//! there. A deletion is stronger than any edit (see `changes`).

use super::*;

/// When a message was edited, and on which device: the greater of two is the one that counts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EditedAt {
    /// Milliseconds since 1970 on that device's clock, or just after the edit it replaced.
    pub at: u64,
    /// That device's identity key.
    pub by: String,
}

impl EditedAt {
    /// `at` as an edit that came from the device `by` says it, if it does.
    pub(super) fn said(at: Option<u64>, by: &str) -> Option<Self> {
        let by = by.to_string();
        at.map(|at| Self { at, by })
    }
}

pub(super) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl StoredMessage {
    /// The time of an edit made here now: later than that of the one it replaces.
    fn next_edit(&self) -> u64 {
        let last = self.edited_at.as_ref().map_or(0, |e| e.at);
        unix_now_ms().max(last.saturating_add(1))
    }

    /// Put `body` in place, unless what is there was edited later. Whether it was.
    pub(super) fn edit(&mut self, body: &str, made: Option<EditedAt>) -> bool {
        if made.is_some() && self.edited_at >= made {
            return false;
        }
        self.body = body.to_string();
        self.edited = true;
        self.sticker = None; // the words replace it
        self.edited_at = made.or(self.edited_at.take());
        true
    }
}

impl History {
    /// An edit of our message `msg_id` to the contact `peer`, made now: to be told
    /// ([`crate::Client::say_change`]) and made here ([`edit_local`](Self::edit_local)).
    pub fn new_edit(&self, peer: &str, msg_id: &str, body: &str) -> Change {
        Change {
            at: self.message(peer, msg_id).map(StoredMessage::next_edit),
            ..Change::edit(msg_id, body)
        }
    }

    /// [`new_edit`](Self::new_edit) in a group.
    pub fn new_group_edit(&self, group_id: &str, msg_id: &str, body: &str) -> Change {
        let m = self.group_message(group_id, msg_id);
        Change {
            at: m.map(StoredMessage::next_edit),
            ..Change::edit(msg_id, body)
        }
    }

    /// What our message `msg_id` to the contact `peer` was edited to, to be told again: the same
    /// edit, not a later one. `None`: it was not edited.
    pub fn last_edit(&self, peer: &str, msg_id: &str) -> Option<Change> {
        let m = self.message(peer, msg_id).filter(|m| m.edited)?;
        Some(Change {
            at: m.edited_at.as_ref().map(|e| e.at),
            ..Change::edit(msg_id, &m.body)
        })
    }

    /// Make an edit of an *outgoing* message here. `me` is this device's identity key.
    pub fn edit_local(&mut self, peer: &str, edit: &Change, me: &str) -> bool {
        let messages = self.conversations.get_mut(peer).map(|c| &mut c.messages);
        let mine = |m: &&mut StoredMessage| {
            Some(&m.msg_id) == edit.msg_id.as_ref() && m.direction == Direction::Outgoing
        };
        let m = messages.and_then(|all| all.iter_mut().find(mine));
        let edited = m.is_some_and(|m| make(m, edit, me));
        self.edited_here(edited, edit)
    }

    /// Make an edit of one of OUR OWN group messages here. The caller verifies ownership; this
    /// only touches the stored copy.
    pub fn edit_group_local(&mut self, group_id: &str, edit: &Change, me: &str) -> bool {
        let messages = self.groups.get_mut(group_id).map(|g| &mut g.messages);
        let it = |m: &&mut StoredMessage| Some(&m.msg_id) == edit.msg_id.as_ref();
        let m = messages.and_then(|all| all.iter_mut().find(it));
        let edited = m.is_some_and(|m| make(m, edit, me));
        self.edited_here(edited, edit)
    }

    fn edited_here(&mut self, edited: bool, edit: &Change) -> bool {
        if let (true, Some(id), Some(body)) = (edited, &edit.msg_id, &edit.body) {
            self.edit_sealed(id, body);
        }
        edited
    }

    /// Apply an inbound group edit: only messages stored under `sender` (the attributed
    /// account key) may be edited by them — a member can never rewrite someone else's.
    pub(super) fn apply_incoming_group_edit(
        &mut self,
        group_id: &str,
        msg_id: &str,
        body: &str,
        sender: &str,
        made: Option<EditedAt>,
    ) {
        let messages = self.groups.get_mut(group_id).map(|g| &mut g.messages);
        let theirs =
            |m: &&mut StoredMessage| m.msg_id == msg_id && m.sender.as_deref() == Some(sender);
        if let Some(m) = messages.and_then(|all| all.iter_mut().find(theirs)) {
            m.edit(body, made);
        }
    }
}

fn make(m: &mut StoredMessage, edit: &Change, me: &str) -> bool {
    let body = edit.body.as_deref().unwrap_or_default();
    m.edit(body, EditedAt::said(edit.at, me))
}
