//! The new device's side of [`handover`](super::handover): what it waits for, and how what comes
//! goes together with what it has already.

use super::handover::Part;
use super::*;

/// Chats deleted while parts are still to come, kept so many.
const DROPPED_KEPT: usize = 200;
/// And so many messages.
const DELETED_KEPT: usize = 2000;
/// The first part of a run that follows the one that came last is looked for so many runs ahead, …
const RUNS_AHEAD: u32 = 4;
/// … and after so many looks for nothing further ahead: a primary that is opened for moments only
/// begins a run each time, and may not get the first part of it out.
const LOOKS_AHEAD: u32 = 8;
const RUNS_FAR_AHEAD: u32 = 24;
/// Two devices' lines about one event are at most so far apart.
const SAME_EVENT_SECS: u64 = 600;

/// The other side: what a linked device still gets from its primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taking {
    pub(crate) key: String,
    /// The run and the part that come next.
    pub(crate) run: u32,
    pub(crate) next: u32,
    /// Is everything still to come, or some of it?
    pub(crate) whole: bool,
    /// Is the short run still to come, that makes up for the time of linking?
    pub(crate) news: bool,
    /// Messages here, of how many.
    #[serde(default)]
    pub got: u64,
    #[serde(default)]
    pub total: u64,
    /// When the last part came, or it was asked for.
    pub moved: u64,
    /// Has the primary heard from this device?
    #[serde(default)]
    pub greeted: bool,
    /// It was asked for again, and an older primary would put all of it here, in one piece
    /// that takes the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) asked: Option<Asked>,
    /// This is the primary, and what it missed comes from a device linked to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) by_primary: bool,
    /// Chats deleted here meanwhile, and when: what was in them until then does not come back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dropped: Vec<(String, u64)>,
    /// Messages deleted here meanwhile, by whoever and in whatever way: the chat or group, and
    /// the id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deleted: Vec<(String, String)>,
}

/// Where the answer to a request is found that an older primary gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub provisioning_id: String,
    pub link_secret_b64: String,
    /// It is there: it only takes the password.
    #[serde(default)]
    pub there: bool,
}

impl Taking {
    pub(crate) fn new(key: String, now: u64) -> Self {
        Self {
            key,
            run: 0,
            next: 0,
            whole: true,
            news: true,
            got: 0,
            total: 0,
            moved: now,
            greeted: false,
            asked: None,
            by_primary: false,
            dropped: Vec::new(),
            deleted: Vec::new(),
        }
    }

    /// Of a primary that does not give out parts: its user has to be asked for what did not come
    /// (`missing`), and it is to hear from this device in any case.
    pub(crate) fn without_key(missing: bool, now: u64) -> Self {
        Self {
            whole: missing,
            news: false,
            ..Self::new(String::new(), now)
        }
    }

    /// Asked for again: under `key`, everything or what is new.
    pub(crate) fn asked_for(key: String, asked: Asked, whole: bool, now: u64) -> Self {
        Self {
            whole,
            greeted: true,
            asked: Some(asked),
            ..Self::new(key, now)
        }
    }

    /// The parts to look for at the `n`th time of asking: the next one and, if that is not there,
    /// the first of a later run (the primary was closed, once or a few times, and began again).
    pub fn where_to_look(&self, n: u32) -> [(u32, u32); 2] {
        let ahead = [RUNS_AHEAD, RUNS_FAR_AHEAD][usize::from(n >= LOOKS_AHEAD)];
        [(self.run, self.next), (self.run + 1 + n % ahead, 0)]
    }

    /// Was there anything to look for parts with?
    pub fn has_key(&self) -> bool {
        !self.key.is_empty()
    }

    /// Is something still to come?
    pub fn waits(&self) -> bool {
        self.whole || self.news
    }

    /// Are chats still to come that a person would miss?
    pub fn whole_waits(&self) -> bool {
        self.whole
    }

    pub fn asked(&self) -> Option<&Asked> {
        self.asked.as_ref()
    }
}

/// The new device.
impl History {
    pub fn taking(&self) -> Option<&Taking> {
        self.taking.as_ref()
    }

    pub(crate) fn begin_taking(&mut self, taking: Taking) {
        self.taking = Some(Taking {
            by_primary: self.is_primary_device(),
            ..taking
        });
    }

    /// Is there something for this device to look for, or the primary to be told that it is there?
    /// (Not what it asked for before it became the primary, or stopped being it.)
    pub fn takes(&self) -> bool {
        let taking = self.taking.as_ref();
        taking
            .is_some_and(|t| t.by_primary == self.is_primary_device() && (t.waits() || !t.greeted))
    }

    /// The primary is told that this device is there.
    pub fn greeted(&mut self) {
        if let Some(t) = &mut self.taking {
            t.greeted = true;
        }
    }

    /// Everything came in one piece after all.
    pub fn took_it_whole(&mut self, now: u64) {
        if let Some(t) = &mut self.taking {
            (t.whole, t.news, t.asked, t.moved) = (false, false, None, now);
        }
    }

    /// What an older primary put down to be opened with the password is there.
    pub fn password_wanted(&mut self) {
        if let Some(a) = self.taking.as_mut().and_then(|t| t.asked.as_mut()) {
            a.there = true;
        }
    }

    /// A chat is deleted here while more of it may be on its way.
    pub(super) fn drop_from_taking(&mut self, id: &str) {
        self.drop_from_taking_until(id, unix_now());
    }

    /// It was deleted elsewhere, at `at`: what was written later is not part of that.
    pub(super) fn drop_from_taking_until(&mut self, id: &str, at: u64) {
        let Some(t) = self.taking.as_mut().filter(|t| t.waits()) else {
            return;
        };
        // (Of two deletions the later one counts, whichever is heard of last.)
        let before = t.dropped.iter().find(|(other, _)| other == id);
        let at = before.map_or(at, |(_, before)| at.max(*before));
        t.dropped.retain(|(other, _)| other != id);
        if t.dropped.len() >= DROPPED_KEPT {
            t.dropped.remove(0);
        }
        t.dropped.push((id.to_string(), at));
    }

    /// The same for one message.
    pub(super) fn deleted_while_taking(&mut self, id: &str, msg_id: &str) {
        let Some(t) = self.taking.as_mut().filter(|t| t.waits()) else {
            return;
        };
        if t.deleted.len() >= DELETED_KEPT {
            t.deleted.remove(0);
        }
        t.deleted.push((id.to_string(), msg_id.to_string()));
    }

    /// Take a part in. False if it is not one that is waited for.
    pub fn take_part(&mut self, mut part: Part, now: u64) -> bool {
        let Some(t) = &mut self.taking else {
            return false;
        };
        let next = part.run == t.run && part.n == t.next;
        if !t.waits() || !(next || (part.run > t.run && part.n == 0)) {
            return false;
        }
        (t.run, t.next, t.moved) = (part.run, part.n + 1, now);
        t.asked = None;
        if part.whole {
            (t.got, t.total, t.whole) = (part.sent, part.total, true);
        }
        if part.last {
            (t.run, t.next) = (part.run + 1, 0);
            if part.whole {
                (t.whole, t.got) = (false, t.total);
            } else {
                t.news = false;
            }
        }
        for (id, msg_id) in &t.deleted {
            for messages in [part.chats.get_mut(id), part.groups.get_mut(id)] {
                messages
                    .into_iter()
                    .for_each(|m| m.retain(|m| m.msg_id != *msg_id));
            }
        }
        let dropped = if part.last && !part.whole {
            t.deleted.clear();
            std::mem::take(&mut t.dropped)
        } else {
            t.dropped.clone()
        };
        self.leave_out_dropped(&mut part, &dropped);
        if let Some(mut base) = part.base.take() {
            base.drop_own_sending();
            self.take_people(&mut base);
            self.merge_from(&base);
        }
        for (id, messages) in &part.chats {
            let c = self.conversations.entry(id.clone()).or_default();
            take_messages(&mut c.messages, messages);
        }
        for (id, messages) in &part.groups {
            if let Some(g) = self.groups.get_mut(id) {
                take_messages(&mut g.messages, messages);
            }
        }
        for (id, upto) in &part.read {
            let thread = match self.groups.get_mut(id) {
                Some(g) => &mut g.messages,
                None => match self.conversations.get_mut(id) {
                    Some(c) => &mut c.messages,
                    None => continue,
                },
            };
            if let Some(at) = thread.iter().position(|m| m.msg_id == *upto) {
                let theirs = |m: &&mut StoredMessage| m.direction == Direction::Incoming;
                for m in thread[..=at].iter_mut().filter(theirs) {
                    m.seen_receipted = true;
                }
            }
        }
        for (name, face) in part.faces {
            if let Some(pin) = self.contacts.get_mut(&name) {
                pin.avatar.get_or_insert(face);
            }
        }
        for (id, face) in part.group_faces {
            if let Some(g) = self.groups.get_mut(&id) {
                g.avatar.get_or_insert(face);
            }
        }
        self.drop_gone();
        // What came for a message before the message did.
        self.apply_early_receipts();
        self.apply_early_changes(|_| true);
        // … and what was read, set or deleted on another device of ours.
        self.settle_settings();
        true
    }

    /// What was deleted here since the linking stays deleted.
    fn leave_out_dropped(&self, part: &mut Part, dropped: &[(String, u64)]) {
        for (id, messages) in part.chats.iter_mut() {
            let theirs = |m: &StoredMessage| m.direction == Direction::Incoming && !m.system;
            messages.retain(|m| !self.is_gone(id, &m.msg_id, theirs(m)));
        }
        for (id, at) in dropped {
            for messages in [part.chats.get_mut(id), part.groups.get_mut(id)] {
                messages
                    .into_iter()
                    .for_each(|m| m.retain(|m| m.sent_at > *at));
            }
            if let Some(base) = &mut part.base {
                base.conversations.remove(id);
                base.groups.remove(id);
                base.contacts.remove(id);
            }
        }
        part.chats.retain(|_, m| !m.is_empty());
        part.groups.retain(|_, m| !m.is_empty());
    }

    /// Of what `merge_from` leaves as it is because it is here already: a request that was
    /// answered on the other device, a contact who goes by another name there, and a group whose
    /// list went on.
    fn take_people(&mut self, base: &mut History) {
        let known = |key: &str| {
            let mut pins = base.contacts.values();
            pins.any(|p| p.request.is_none() && p.identity_key == key)
        };
        self.contacts
            .retain(|_, p| p.request.is_none() || !known(&p.identity_key));
        let mut newer = Vec::new();
        for (name, theirs) in &base.contacts {
            let key = &theirs.identity_key;
            if theirs.request.is_some() || name == key || self.contacts.contains_key(name) {
                continue;
            }
            // They had that name before, by what is known here, and what they go by now was not
            // known there yet: that is newer.
            match self.present_name(key).filter(|now| now != name) {
                Some(now) if self.has_had_name(key, name) && !base.has_had_name(key, now) => {
                    newer.push((key.clone(), now.to_string()));
                }
                _ => {
                    self.rename_contact(key, name);
                }
            }
        }
        for (key, now) in newer {
            base.rename_contact(&key, &now);
        }
        let epoch = |g: &GroupRecord| g.admin.as_ref().map(|a| a.epoch_seq);
        for (id, theirs) in &base.groups {
            let Some(g) = self.groups.get_mut(id) else {
                continue;
            };
            if epoch(theirs) <= epoch(g) {
                continue;
            }
            let mut mine = std::mem::replace(g, theirs.clone());
            g.messages = std::mem::take(&mut mine.messages);
            // (What our user set for it comes apart as well, with its times: `own_settings`.)
            (g.muted_until, g.pinned) = (mine.muted_until, mine.pinned);
            (g.archived, g.unread) = (mine.archived, mine.unread);
            // (Pictures come apart: a newer one is behind this, if it was not removed.)
            if theirs.set.picture <= mine.set.picture {
                g.avatar = mine.avatar.clone();
            }
            self.merge_settings(id, &mine);
        }
    }

    /// What is the account's own and not of any chat, from the device this one was linked by:
    /// its picture, who may write to it, the names it had, and the groups it left.
    pub(crate) fn take_own(&mut self, from: &History) {
        self.left_groups = from.left_groups.clone();
        self.take_picture(from);
        self.open_messaging = from.open_messaging;
        self.request_text_allowed = from.request_text_allowed;
        self.previous_usernames = from.previous_usernames.clone();
        self.own_rename_times = from.own_rename_times.clone();
    }
}

/// `src`, a stretch of the same thread, into `dst`: what is new in its place, and the marks of
/// what is here already brought up to date.
pub(super) fn take_messages(dst: &mut Vec<StoredMessage>, src: &[StoredMessage]) {
    let theirs: HashMap<&str, &StoredMessage> =
        src.iter().map(|m| (m.msg_id.as_str(), m)).collect();
    for m in dst.iter_mut() {
        if let Some(t) = theirs.get(m.msg_id.as_str()) {
            m.catch_up(t);
        }
    }
    one_line_for_one_event(dst, src);
    order::merge_stretch(dst, src);
}

/// Every device writes the lines about an event ("Disappearing messages: 1 day", "Missed call")
/// itself, each under an id of its own. One of `dst` that `src` has too takes the id it has
/// there: it is the same line from here on, and the ones around it find their place by it.
fn one_line_for_one_event(dst: &mut [StoredMessage], src: &[StoredMessage]) {
    let theirs: HashSet<&str> = src.iter().map(|m| m.msg_id.as_str()).collect();
    let here: HashSet<String> = dst.iter().map(|m| m.msg_id.clone()).collect();
    let mut own: Vec<&mut StoredMessage> = dst
        .iter_mut()
        .filter(|m| m.system && !theirs.contains(m.msg_id.as_str()))
        .collect();
    for m in src {
        if own.is_empty() {
            break;
        }
        if !m.system || here.contains(&m.msg_id) {
            continue;
        }
        let same = |o: &&mut StoredMessage| {
            o.body == m.body && o.sent_at.abs_diff(m.sent_at) <= SAME_EVENT_SECS
        };
        // One for one: two missed calls are two.
        if let Some(at) = own.iter().position(same) {
            own.remove(at).msg_id = m.msg_id.clone();
        }
    }
}

impl StoredMessage {
    /// Another device of ours has the same message: what happened to it there and not here.
    fn catch_up(&mut self, there: &StoredMessage) {
        self.status = self.status.max(there.status);
        self.seen_receipted |= there.seen_receipted;
        self.pinned |= there.pinned;
        self.epoch = self.epoch.or(there.epoch); // (see `had`)
        let later = there.edited_at > self.edited_at || !self.edited;
        if there.edited && later {
            self.body = there.body.clone();
            self.sticker = there.sticker.clone();
            self.edited = true;
            self.edited_at = there.edited_at.clone();
        }
        for r in &there.reactions {
            let same = |o: &Reaction| o.reactor == r.reactor && o.emoji == r.emoji;
            if !self.reactions.iter().any(same) {
                self.reactions.push(r.clone());
            }
        }
    }
}
