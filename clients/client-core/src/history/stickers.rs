//! Which pictures the history needs. It names them ([`StickerRef`]); a shell keeps them, and
//! takes away what nothing here names any more.

use std::collections::HashSet;

use super::*;

impl History {
    /// The message `msg_id` of a group, just recorded with the words that stand for it, is
    /// `sticker` — unless an edit that came first has put other words in its place.
    pub(super) fn set_group_sticker(&mut self, group_id: &str, msg_id: &str, sticker: StickerRef) {
        let messages = self.groups.get_mut(group_id).map(|g| &mut g.messages);
        let m = messages.and_then(|m| m.iter_mut().find(|m| m.msg_id == msg_id));
        if let Some(m) = m.filter(|m| !m.edited) {
            m.sticker = Some(sticker);
        }
    }

    /// The pictures of every sticker anything here shows or has still to send, by their hash:
    /// messages in threads, those on their way out, those of a group held back until their
    /// sender is known to be a member, and those that wait for a name to be looked up.
    pub fn sticker_pictures(&self) -> HashSet<&str> {
        let threads = self.conversations.values().map(|c| &c.messages);
        let threads = threads.chain(self.groups.values().map(|g| &g.messages));
        let shown = threads.flatten().filter_map(|m| m.sticker.as_ref());
        let waiting = self.unsent.iter().filter_map(|m| m.sticker.as_ref());
        let held = self.held_group_content.values().flatten();
        let held = held.filter_map(|h| match &h.content {
            HeldGroupContent::Message { sticker, .. } => sticker.as_ref(),
            _ => None,
        });
        shown
            .chain(waiting)
            .chain(held)
            .chain(self.waiting_stickers())
            .map(|s| s.hash.as_str())
            .collect()
    }
}
