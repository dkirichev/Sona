//! Edits and deletions of 1:1 messages, on their way in both directions.
//!
//! **Out** ([`PendingChange`]): a change the user made here is recorded until it has gone to
//! every device it is for — the contact's and our own others. The devices known here get it at
//! once, through the durable outbox, network or not; which others there are only the relay can
//! say, so the change stays on this list until it has (`Client::say_change`,
//! `Client::complete_change`).
//!
//! **In**: a change can reach a device before the message it is about. The two may come from two
//! different devices of the same account, or the message as a copy that waited out its jitter;
//! or this device has not heard yet whose device the change is from. It is kept ([`Early`]) and
//! applied when the message lands or the roster is pinned.
//!
//! A deletion is remembered after it was applied, too ([`Gone`]): an account's primary device
//! passes what it receives on to the others, and one that was offline for a day passes on a
//! message the others had directly, and deleted, the day before.
//!
//! A device whose keys are not at the relay (it is being linked) may have the message all the
//! same, from the history it was given, or be owed it ([`Owed`]). So a change that has gone to
//! everybody else stays on the list for it, set aside ([`PendingChange::aside`]): it is told, as
//! it gets what it is owed, once a session with it can be opened.
//!
//! What is stored are optional fields a build that does not know them ignores. No enum may go
//! in here: a history that does not parse opens as an empty one.

use super::*;

/// How long a change waits for its message, and a deletion is remembered: as long as the relay
/// keeps a message for a device that is away.
const KEEP_SECS: u64 = 30 * 24 * 3600;
/// How many changes wait for their message (in all, and from one device), and how much text
/// they may hold together.
pub(super) const EARLY_KEPT: usize = 256;
const EARLY_PER_DEVICE: usize = EARLY_KEPT / 4;
const EARLY_BYTES: usize = 256 * 1024;
/// How many deletions are remembered, in all and for one conversation.
const GONE_KEPT: usize = 2048;
const GONE_PER_CONVO: usize = 512;
/// How many changes are kept for devices without keys (oldest forgotten first).
const ASIDE_KEPT: usize = 1000;
/// The longest message id anyone uses, and the longest key.
pub(super) const MAX_ID: usize = 64;
/// How many messages of each side the deletion of a conversation names, and how many are read.
const UPTO_NAMED: usize = 8;
const UPTO_READ: usize = 4 * UPTO_NAMED;

/// What happens to a message, or to a whole conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// The message; `None`: every message of the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<String>,
    /// Its new text; `None`: it is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// When the text was changed ([`EditedAt::at`]); `None` from v0.1.74 and before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// With the whole conversation: how far. `None` (from v0.1.73): all there is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upto: Option<Upto>,
}

/// What a conversation held on the device that deleted it. The deletion may be days on its way,
/// and what was written meanwhile is not part of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upto {
    /// The last messages of the account the deletion is from…
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent: Vec<String>,
    /// …and the last it was sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub got: Vec<String>,
    /// When, on that device's clock: for a side of which none of these is here.
    pub at: u64,
}

impl Upto {
    /// The same, said by the other side.
    pub fn flipped(self) -> Self {
        Self {
            sent: self.got,
            got: self.sent,
            at: self.at,
        }
    }

    /// What is read of one that came in: so many of each side, each as long as an id can be.
    fn as_read(&self) -> Self {
        let read = |ids: &[String]| -> Vec<String> {
            let ids = ids.iter().take(UPTO_READ);
            ids.filter(|id| id.len() <= MAX_ID).cloned().collect()
        };
        Self {
            sent: read(&self.sent),
            got: read(&self.got),
            at: self.at,
        }
    }

    /// The name under which it is remembered that this was done.
    fn done_as(&self) -> String {
        format!("chat {}", self.at)
    }
}

impl Change {
    /// An edit that does not say when it was made ([`History::new_edit`] does).
    pub fn edit(msg_id: &str, body: &str) -> Self {
        Self {
            msg_id: Some(msg_id.to_string()),
            body: Some(body.to_string()),
            at: None,
            upto: None,
        }
    }

    pub fn delete(msg_id: &str) -> Self {
        Self {
            msg_id: Some(msg_id.to_string()),
            body: None,
            at: None,
            upto: None,
        }
    }

    /// The conversation as far as `upto` (`History::conversation_upto`, before it is deleted).
    pub fn delete_conversation(upto: Option<Upto>) -> Self {
        Self {
            msg_id: None,
            body: None,
            at: None,
            upto,
        }
    }
}

/// A change made on this device that may not have gone to every device yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChange {
    pub id: String,
    /// The conversation: the peer's identity key.
    pub convo: String,
    /// The peer's username.
    pub username: String,
    pub change: Change,
    /// The devices it was sealed for, theirs and ours: mailbox and identity key.
    #[serde(default)]
    pub sealed_for: Vec<(String, String)>,
    /// The devices it could not be sealed for when they were last compared: there was no session
    /// with them, or enough waited for them already.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<(String, String)>,
    /// Since when it waits only for the keys of those, asked for ever more rarely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aside: Option<u64>,
}

/// A change whose message is not here, or whose sender is not known yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Early {
    /// The identity key of the device that sent it.
    device: String,
    /// From one of our own devices: the conversation it is in.
    #[serde(default)]
    peer: Option<String>,
    /// …and whether the message is the peer's (passed on by our primary device) or ours.
    #[serde(default)]
    theirs: bool,
    /// Empty: the whole conversation, as far as `upto`.
    msg_id: String,
    #[serde(default)]
    body: Option<String>,
    /// When it was edited ([`Change::at`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edited: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upto: Option<Upto>,
    at: u64,
}

/// A message that was deleted here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Gone {
    pub(super) convo: String,
    msg_id: String,
    /// The peer's message, not ours.
    #[serde(default)]
    theirs: bool,
    /// Only here, by the user's own hand: history taken over from another device may bring it
    /// back.
    #[serde(default)]
    here_only: bool,
    at: u64,
}

impl Early {
    /// About how much room it takes.
    fn size(&self) -> usize {
        let upto = self.upto.iter().flat_map(|u| u.sent.iter().chain(&u.got));
        let texts = upto.chain([&self.device, &self.msg_id]);
        let texts = texts.chain(&self.peer).chain(&self.body);
        128 + texts.map(|text| text.len() + 4).sum::<usize>()
    }
}

impl History {
    // ── Out ──────────────────────────────────────────────────────────────────

    /// Record a change made here. One before it of the same message has nothing left to say.
    pub fn queue_change(&mut self, c: PendingChange) {
        self.changes.retain(|old| {
            !(old.convo == c.convo
                && (c.change.msg_id.is_none() || old.change.msg_id == c.change.msg_id))
        });
        self.changes.push(c);
    }

    /// Our message `msg_id`, which nobody has, is only typed again: what was said of it while it
    /// was on its way is not sent any more. It goes out as it reads by then, and an edit from
    /// before would arrive first, wait there for it, and be put over what it says.
    pub(super) fn withdraw_changes_of(&mut self, msg_id: &str) {
        self.outbox.retain(|i| i.about.as_deref() != Some(msg_id));
        self.changes
            .retain(|c| c.change.msg_id.as_deref() != Some(msg_id));
        self.withdraw_group_changes_of(msg_id);
    }

    /// The changes some device may be without, oldest first.
    pub fn pending_changes(&self) -> &[PendingChange] {
        &self.changes
    }

    /// The change `id` was sealed for these devices too; it could not be for those `without`
    /// a session.
    pub fn change_sealed_for(
        &mut self,
        id: &str,
        devices: Vec<(String, String)>,
        without: Vec<(String, String)>,
    ) {
        if let Some(c) = self.changes.iter_mut().find(|c| c.id == id) {
            c.sealed_for.extend(devices);
            c.without = without;
        }
    }

    /// The change `id` waits only for devices that have no keys, and has long enough.
    pub fn set_change_aside(&mut self, id: &str, now: u64) {
        if let Some(c) = self.changes.iter_mut().find(|c| c.id == id) {
            c.aside.get_or_insert(now);
        }
        while self.changes.iter().filter(|c| c.aside.is_some()).count() > ASIDE_KEPT {
            let oldest = self.changes.iter().position(|c| c.aside.is_some());
            self.changes.remove(oldest.expect("there are some"));
        }
    }

    /// The devices that changes set aside wait for, by their keys. What is long past is
    /// forgotten.
    pub fn changes_wait_for(&mut self, now: u64) -> Vec<String> {
        self.changes.retain(|c| {
            let since = c.aside.unwrap_or(now);
            now.saturating_sub(since) < KEEP_SECS
        });
        let aside = self.changes.iter().filter(|c| c.aside.is_some());
        aside
            .filter(|c| !self.peer_blocked(&c.convo))
            .flat_map(|c| c.without.iter().map(|(_, key)| key.clone()))
            .collect()
    }

    /// Is `device` (its key, or its mailbox) without a change it is to be told of? (Not while the
    /// contact it is said to is blocked.)
    pub fn change_waits_for(&self, device: &str) -> bool {
        let is = |(mailbox, key): &(String, String)| mailbox == device || key == device;
        let mut without = self.changes.iter().filter(|c| c.without.iter().any(is));
        without.any(|c| !self.peer_blocked(&c.convo))
    }

    /// The conversation with the contact `from` goes on under their key `to`, and with it what
    /// was changed in it and what is gone from it.
    pub(super) fn changes_move(&mut self, from: &str, to: &str) {
        for c in self.changes.iter_mut().filter(|c| c.convo == from) {
            c.convo = to.to_string();
        }
        for g in self.gone.iter_mut().filter(|g| g.convo == from) {
            g.convo = to.to_string();
        }
    }

    /// The contact `peer` goes by `username` now: their devices are asked for under that name.
    pub(super) fn changes_go_to(&mut self, peer: &str, username: &str) {
        for c in self.changes.iter_mut().filter(|c| c.convo == peer) {
            c.username = username.to_string();
        }
    }

    /// The change `id` has gone to everyone it can go to.
    pub fn change_done(&mut self, id: &str) {
        self.changes.retain(|c| c.id != id);
    }

    // ── In ───────────────────────────────────────────────────────────────────

    /// A change by the contact whose `device` sent it, of what they sent.
    pub(super) fn change_from_peer(&mut self, device: &str, change: &Change, now: u64) {
        self.change_from(device, None, change, true, now);
    }

    /// A change another of our own devices tells of: one made there to a message of ours, or —
    /// `theirs` — one the peer made, which only our primary device was told of.
    pub(super) fn change_from_own_device(
        &mut self,
        device: &str,
        peer: &str,
        change: &Change,
        theirs: bool,
        now: u64,
    ) {
        match &change.msg_id {
            // One of a group's messages, deleted there for ourselves.
            Some(id) if self.groups.contains_key(peer) => {
                if self.is_own_device(device) && change.body.is_none() {
                    self.delete_group_message(peer, id);
                    self.remember_gone(peer, id, true, false, now);
                }
            }
            _ => self.change_from(device, Some(peer), change, theirs, now),
        }
    }

    fn change_from(
        &mut self,
        device: &str,
        peer: Option<&str>,
        change: &Change,
        theirs: bool,
        now: u64,
    ) {
        if change.msg_id.is_none() && change.upto.is_none() {
            // All there is, now or not at all: later that would be something else.
            match peer {
                None => self.conversation_deleted(&self.attribute_device(device), None, theirs),
                Some(peer) if self.is_own_device(device) => {
                    self.conversation_deleted(&self.thread_of(peer), None, theirs)
                }
                Some(_) => {}
            }
            return;
        }
        let upto = match &change.msg_id {
            None => change.upto.as_ref().map(Upto::as_read),
            Some(id) if id.is_empty() => return,
            Some(_) => None,
        };
        self.apply_or_keep(
            Early {
                device: device.to_string(),
                peer: peer.map(str::to_string),
                theirs,
                msg_id: change.msg_id.clone().unwrap_or_default(),
                body: change.body.clone(),
                edited: change.at,
                upto,
                at: now,
            },
            now,
        );
    }

    /// What the conversation with `peer` holds: how far its deletion here goes elsewhere.
    pub fn conversation_upto(&self, peer: &str, now: u64) -> Upto {
        let last = |side: Direction| -> Vec<String> {
            let of_side = |m: &&StoredMessage| m.direction == side && !m.system;
            let messages = self.messages(peer).iter().rev().filter(of_side);
            messages
                .take(UPTO_NAMED)
                .map(|m| m.msg_id.clone())
                .collect()
        };
        Upto {
            sent: last(Direction::Outgoing),
            got: last(Direction::Incoming),
            at: now,
        }
    }

    /// `event`, just opened, may be the deletion of a conversation that does not say how far:
    /// as far as there is one here now. This device passes it on (`Client::forward_change`) and
    /// may have been away: the others have had more since.
    pub fn note_upto(&self, event: &mut InboundEvent) {
        let InboundEvent::ChatDeleted {
            sender_identity_key,
            upto: upto @ None,
            ..
        } = event
        else {
            return;
        };
        let convo = self.attribute_device(sender_identity_key);
        let last = self.messages(&convo).iter().map(|m| m.sent_at).max();
        let said_here = self.conversation_upto(&convo, last.unwrap_or_default());
        *upto = Some(said_here.flipped());
    }

    /// We deleted the conversation on another of our devices, as far as `upto`. (Once: "for both"
    /// is told as a [`Change`] as well, and what was written after that is not part of it.)
    pub(super) fn conversation_deleted_by_us(&mut self, convo: &str, upto: Option<&Upto>) {
        let upto = upto.map(Upto::as_read);
        let done = |upto: &Upto| self.is_gone(convo, &upto.done_as(), false);
        if !upto.as_ref().is_some_and(done) {
            self.conversation_deleted(convo, upto.as_ref(), false);
        }
    }

    /// The conversation was deleted elsewhere: by the peer (`theirs`), or by us on another
    /// device; as far as `upto`, if it says. What this device was still sending is not part of
    /// it: that goes out as something new.
    fn conversation_deleted(&mut self, convo: &str, upto: Option<&Upto>, theirs: bool) {
        let now = unix_now();
        let doomed: Vec<(String, bool)> = match upto {
            Some(upto) => self.deleted_with(convo, upto, theirs),
            None => self.messages(convo).iter().map(named).collect(),
        };
        let ids: std::collections::HashSet<&str> = doomed.iter().map(|(id, _)| &**id).collect();
        for id in self.contact_unsent(convo) {
            if upto.is_none() || ids.contains(id.as_str()) {
                self.unseal_or_finish(&id);
            }
        }
        // Remembered: the peer's latest, which another device may still pass on, and what the
        // deletion names, here or not.
        let incoming: Vec<&String> = doomed.iter().filter(|d| d.1).map(|d| &d.0).collect();
        for id in &incoming[incoming.len().saturating_sub(GONE_PER_CONVO)..] {
            self.remember_gone(convo, id, true, false, now);
        }
        if let Some(upto) = upto {
            for (ids, incoming) in [(&upto.sent, theirs), (&upto.got, !theirs)] {
                for id in ids.iter().take(UPTO_READ) {
                    self.remember_gone(convo, id, incoming, false, now);
                }
            }
            self.remember_gone(convo, &upto.done_as(), theirs, false, now);
        }
        // The rest of it may still be on its way here from the device this one was linked by.
        self.drop_from_taking_until(convo, upto.map_or(now, |upto| upto.at));
        if let Some(c) = self.conversations.get_mut(convo) {
            c.messages.retain(|m| !ids.contains(m.msg_id.as_str()));
            if c.messages.is_empty() {
                self.conversations.remove(convo);
            }
        }
    }

    /// The messages of `convo` that go with it (and whether each is the peer's): on each side
    /// those up to the last one named, in this device's order. A side of which none is here,
    /// by the time they were sent.
    fn deleted_with(&self, convo: &str, upto: &Upto, theirs: bool) -> Vec<(String, bool)> {
        let messages = self.messages(convo);
        let last = |side: Direction, ids: &[String]| {
            let ids = &ids[..ids.len().min(UPTO_READ)];
            messages
                .iter()
                .rposition(|m| m.direction == side && !m.system && ids.contains(&m.msg_id))
        };
        let (incoming, outgoing) = match theirs {
            true => (&upto.sent, &upto.got),
            false => (&upto.got, &upto.sent),
        };
        let incoming = last(Direction::Incoming, incoming);
        let outgoing = last(Direction::Outgoing, outgoing);
        let goes = |(n, m): (usize, &StoredMessage)| {
            let (last, by_time) = match m.direction {
                // (What this device noted itself, a call for example, nobody can name.)
                _ if m.system => (incoming.max(outgoing), true),
                Direction::Incoming => (incoming, incoming.is_none()),
                Direction::Outgoing => (outgoing, outgoing.is_none()),
            };
            last.is_some_and(|last| n <= last) || by_time && m.sent_at <= upto.at
        };
        let all = messages.iter().enumerate();
        all.filter(|&nm| goes(nm)).map(|(_, m)| named(m)).collect()
    }

    fn apply_or_keep(&mut self, e: Early, now: u64) {
        self.early_changes
            .retain(|k| now.saturating_sub(k.at) < KEEP_SECS);
        // One word on a message from one device: that it is deleted, or its latest edit.
        let same = |k: &Early| k.device == e.device && k.peer == e.peer && k.msg_id == e.msg_id;
        let stands = |k: &Early| k.body.is_none() || (e.edited.is_some() && k.edited > e.edited);
        let mut before = self.early_changes.iter().filter(|k| same(k));
        if e.body.is_some() && before.any(stands) {
            return;
        }
        self.early_changes.retain(|k| !same(k));
        let named = |peer: &String| peer.len() <= MAX_ID;
        if e.msg_id.len() > MAX_ID
            || !e.peer.as_ref().is_none_or(named)
            || self.apply_early(&e, now)
        {
            return;
        }
        let same = |k: &Early| k.device == e.device;
        if self.early_changes.iter().filter(|k| same(k)).count() >= EARLY_PER_DEVICE {
            if let Some(oldest) = self.early_changes.iter().position(same) {
                self.early_changes.remove(oldest);
            }
        }
        self.early_changes.push(e);
        let mut bytes: usize = self.early_changes.iter().map(Early::size).sum();
        while self.early_changes.len() > EARLY_KEPT || bytes > EARLY_BYTES {
            bytes -= self.early_changes.remove(0).size();
        }
    }

    /// Whose message `e` is about: the conversation, and which side's. `None`: not known yet.
    fn change_target(&self, e: &Early) -> Option<(String, Direction)> {
        let direction = if e.theirs {
            Direction::Incoming
        } else {
            Direction::Outgoing
        };
        match &e.peer {
            None => Some((self.attribute_device(&e.device), direction)),
            Some(peer) => self
                .is_own_device(&e.device)
                .then(|| (self.thread_of(peer), direction)),
        }
    }

    /// Apply `e`, if its message is here. A deletion of one that is gone already needs nothing.
    fn apply_early(&mut self, e: &Early, now: u64) -> bool {
        let Some((convo, direction)) = self.change_target(e) else {
            return false;
        };
        let theirs = direction == Direction::Incoming;
        if let Some(upto) = &e.upto {
            // (From a device not heard of there is no conversation but its account's.)
            if e.peer.is_none() && !self.knows_convo(&convo) {
                return false;
            }
            if !self.is_gone(&convo, &upto.done_as(), theirs) {
                self.conversation_deleted(&convo, Some(upto), theirs);
            }
            return true;
        }
        if self.is_gone(&convo, &e.msg_id, theirs) {
            return true;
        }
        let Some(m) = self
            .conversations
            .get_mut(&convo)
            .and_then(|c| c.messages.iter_mut().find(|m| m.msg_id == e.msg_id))
            .filter(|m| m.direction == direction && !m.system)
        else {
            return false;
        };
        match &e.body {
            Some(body) => {
                let edited = m.edit(body, EditedAt::said(e.edited, &e.device));
                if edited && !theirs {
                    self.edit_sealed(&e.msg_id, body);
                }
            }
            None => {
                if !theirs {
                    self.cancel_unsent(&e.msg_id);
                }
                self.delete_from_thread(&convo, &e.msg_id);
                self.remember_gone(&convo, &e.msg_id, theirs, false, now);
            }
        }
        true
    }

    /// Is `convo` a contact's, or one there is a conversation with?
    pub(super) fn knows_convo(&self, convo: &str) -> bool {
        self.conversations.contains_key(convo)
            || self.contacts.values().any(|c| c.identity_key == convo)
    }

    /// Message `msg_id` was recorded: whatever came for it before it did is applied.
    pub(super) fn apply_early_changes_to(&mut self, msg_id: &str) {
        if self.early_changes.iter().any(|e| e.msg_id == msg_id) {
            self.apply_early_changes(|e| e.msg_id == msg_id);
        }
    }

    /// Apply what was kept, of what `which` picks, and can be by now.
    pub(super) fn apply_early_changes(&mut self, which: impl Fn(&Early) -> bool) {
        if self.early_changes.is_empty() {
            return;
        }
        let now = unix_now();
        for e in std::mem::take(&mut self.early_changes) {
            if !which(&e) || !self.apply_early(&e, now) {
                self.early_changes.push(e);
            }
        }
    }

    // ── What is deleted stays deleted ────────────────────────────────────────

    pub(super) fn remember_gone(
        &mut self,
        convo: &str,
        msg_id: &str,
        theirs: bool,
        here_only: bool,
        now: u64,
    ) {
        if msg_id.len() > MAX_ID || self.is_gone(convo, msg_id, theirs) {
            return;
        }
        self.gone.retain(|g| now.saturating_sub(g.at) < KEEP_SECS);
        // One conversation's deletions do not push out the others'.
        let same = |g: &Gone| g.convo == convo;
        if self.gone.iter().filter(|g| same(g)).count() >= GONE_PER_CONVO {
            if let Some(oldest) = self.gone.iter().position(same) {
                self.gone.remove(oldest);
            }
        } else if self.gone.len() >= GONE_KEPT {
            self.gone.remove(0);
        }
        self.gone.push(Gone {
            convo: convo.to_string(),
            msg_id: msg_id.to_string(),
            theirs,
            here_only,
            at: now,
        });
    }

    /// Was this message deleted here? It is not recorded again, whoever brings it.
    pub(super) fn is_gone(&self, convo: &str, msg_id: &str, theirs: bool) -> bool {
        self.gone
            .iter()
            .any(|g| g.msg_id == msg_id && g.theirs == theirs && g.convo == convo)
    }

    /// Does `event` bring a message that was deleted here?
    pub(crate) fn brings_back_gone(&self, event: &InboundEvent) -> bool {
        if self.gone.is_empty() {
            return false;
        }
        match event {
            InboundEvent::Message {
                sender_identity_key: from,
                msg_id,
                ..
            }
            | InboundEvent::Attachment {
                sender_identity_key: from,
                msg_id,
                ..
            }
            | InboundEvent::ForwardedIncoming {
                from_key: from,
                msg_id,
                ..
            } => self.is_gone(&self.attribute_device(from), msg_id, true),
            InboundEvent::SelfSentText {
                peer_key, msg_id, ..
            }
            | InboundEvent::SelfSentFile {
                peer_key, msg_id, ..
            } => self.is_gone(&self.thread_of(peer_key), msg_id, false),
            InboundEvent::GroupMessage {
                group_id, msg_id, ..
            }
            | InboundEvent::GroupAttachment {
                group_id, msg_id, ..
            } => self.is_gone(group_id, msg_id, true),
            _ => false,
        }
    }

    /// The conversation is being deleted here, by the user's own hand: the peer's latest
    /// messages are those another device may still pass on.
    pub(super) fn remember_conversation_gone(&mut self, convo: &str) {
        let theirs = |m: &&StoredMessage| m.direction == Direction::Incoming && !m.system;
        let messages = self.messages(convo).iter().filter(theirs);
        let ids: Vec<String> = messages.map(|m| m.msg_id.clone()).collect();
        let now = unix_now();
        for id in &ids[ids.len().saturating_sub(GONE_PER_CONVO)..] {
            self.remember_gone(convo, id, true, true, now);
        }
    }

    /// History from another device was merged in: what was deleted for everyone stays deleted,
    /// and what was deleted only here and is back is not gone any more.
    pub(super) fn drop_gone(&mut self) {
        let ids: std::collections::HashSet<(&str, &str)> = self
            .gone
            .iter()
            .filter(|g| !g.here_only)
            .map(|g| (g.convo.as_str(), g.msg_id.as_str()))
            .collect();
        for (convo, c) in &mut self.conversations {
            c.messages
                .retain(|m| !ids.contains(&(convo.as_str(), m.msg_id.as_str())));
        }
        if self.gone.iter().any(|g| g.here_only) {
            let here: std::collections::HashSet<(&str, &str)> = self
                .conversations
                .iter()
                .flat_map(|(convo, c)| c.messages.iter().map(|m| (&**convo, &*m.msg_id)))
                .collect();
            self.gone
                .retain(|g| !(g.here_only && here.contains(&(&*g.convo, &*g.msg_id))));
        }
    }
}

/// A message as [`Gone`] names it: its id, and whether it is the peer's.
fn named(m: &StoredMessage) -> (String, bool) {
    let theirs = m.direction == Direction::Incoming && !m.system;
    (m.msg_id.clone(), theirs)
}
