//! Messages the user sent from this device that are not out yet.
//!
//! A message is recorded here the moment it is sent, before anything is asked of the relay,
//! and stays until every device of its recipient has a copy waiting at the relay. It goes
//! through two steps:
//!
//! 1. **Typed.** Only its text is kept. Nothing is sealed for a recipient whose devices
//!    cannot be asked for: a device linked before the network came back would never get the
//!    message. The thread shows it last, as "sending".
//! 2. **Sealed** ([`History::seal_unsent`]). In one step — one write of the history — it is
//!    recorded in its thread and its sealed envelopes join the durable outbox. From here on
//!    a retry of any kind (after an outage, a refusal, a lock, a restart) posts those same
//!    envelopes, in the order they were sealed, which is what the relay and the receiving
//!    devices recognise a repeat by.
//!
//! [`History::outbox_accepted`] takes a message off the list once the last of its
//! recipient's copies got in. What cannot be cured by waiting leaves it here with a reason
//! ([`Unsent::failed`]) until the user retries or deletes it: as only typed again if nobody
//! has it; still sealed, in its thread, if somebody has it or may ([`Unsent::in_doubt`]).
//!
//! **A build that does not know this list** opens the history as before and ignores it: a
//! sealed message is in its thread and its envelopes in the outbox, both in their old form,
//! so it goes out; one only typed is not shown (rather than shown as sent), and is gone once
//! that build writes the history. Nothing here may be added to an existing enum or made a
//! required field: a history that does not parse opens as an empty one.

use std::sync::Arc;

use super::posts::Posts;
use super::*;
use protocol_types::Envelope;

/// How long the devices a sealed message was sealed to are taken as current. A copy that
/// has waited longer goes out only after they have been compared again
/// ([`Sealed::needs_check`]).
pub const RECHECK_SECS: u64 = 10;

/// How long after a lock what was sealed before it is still posted. No copy waits for its size,
/// or for a relay that refuses, longer than two of the relay's minutes. Nobody can look at the
/// recipient's devices meanwhile: that is made up for at the unlock
/// ([`History::outbox_landed`]).
pub const AFTER_LOCK_SECS: u64 = 180;

/// A message sent from this device that is not out yet (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsent {
    /// The id it has everywhere: here, on the wire, and on every device that gets it.
    pub msg_id: String,
    /// The conversation: the peer's identity key, or the group's id.
    pub convo: String,
    /// For a contact: the name it was sent to.
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub group: bool,
    /// The text; for an attachment, its filename.
    pub body: String,
    #[serde(default)]
    pub reply: Option<crate::ReplyRef>,
    /// An attachment that is already uploaded.
    #[serde(default)]
    pub attachment: Option<crate::AttachmentRef>,
    #[serde(default)]
    pub forwarded: bool,
    /// The sticker it is; `body` is then the fallback ([`crate::sticker`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker: Option<StickerRef>,
    /// That sticker's picture, for sealing it. Not at rest here: a shell that has it puts it
    /// in the message it asks to have sealed.
    #[serde(skip)]
    pub picture: Option<Arc<Sticker>>,
    /// When the user sent it, on this device's clock.
    pub typed_at: u64,
    #[serde(default)]
    pub sealed: Option<Sealed>,
    /// For a group: the keys of members who were let in after it was written, as far as this device
    /// knew. It is not for them, however long it waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_for: Vec<String>,
    /// For a group: the number of the list of members it was written under (see `had`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// Why it will not go out by itself (`None`: it is waiting to).
    #[serde(default)]
    pub failed: Option<String>,
    /// What is known of its posts. At rest: whether the relay may have a copy
    /// (`posts::at_rest`).
    #[serde(
        default,
        rename = "maybe_there",
        skip_serializing_if = "Posts::nowhere",
        with = "super::posts::at_rest"
    )]
    pub posts: Posts,
}

/// What a waiting message was sealed as.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    /// The send time every copy carries (disappearing timers count from it).
    pub at: u64,
    /// When the recipient's devices were last compared with `devices`.
    pub checked_at: u64,
    /// The disappearing timer every copy carries (0: off).
    #[serde(default)]
    pub expire_secs: u64,
    /// The recipient's devices it has a copy for, in or waiting: mailbox and identity key.
    pub devices: Vec<(String, String)>,
    /// The copies for our own other devices: mailbox and envelope id.
    #[serde(default)]
    pub own: Vec<(String, String)>,
    /// The message it follows in the thread, named to our own devices.
    #[serde(default)]
    pub after: Option<String>,
}

impl Sealed {
    /// Has a copy of this waited so long that the recipient's devices must be compared again
    /// before it goes? Sooner than [`RECHECK_SECS`] for a message about to disappear: its
    /// time runs from when it was sealed (see [`outlived`](Self::outlived)).
    pub fn needs_check(&self, now: u64) -> bool {
        // A clock set back makes everything look checked in the future: check.
        now < self.checked_at || now - self.checked_at > self.check_within()
    }

    fn check_within(&self) -> u64 {
        match self.expire_secs {
            0 => RECHECK_SECS,
            t => RECHECK_SECS.min(t / 4),
        }
    }

    /// Has a disappearing message waited out so much of its time that it would reach its
    /// recipient nearly or wholly gone?
    pub fn outlived(&self, now: u64) -> bool {
        self.expire_secs > 0 && now.saturating_sub(self.at) > self.expire_secs / 4
    }
}

/// A message sealed for sending: the values its copies carry, and the copies.
#[derive(Debug, Clone)]
pub struct SealedCopies {
    pub sent_at: u64,
    pub expire_secs: u64,
    /// The message it follows in the thread, as its copies to our own devices name it.
    pub after: Option<String>,
    /// To the recipient's devices, or every member's: each with that device's identity key.
    pub theirs: Vec<(Envelope, String)>,
    /// To our own other devices.
    pub ours: Vec<Envelope>,
    /// The devices it was not sealed for, theirs and ours: no session with them can be opened
    /// yet, or something older is to reach them first. They are owed it.
    pub owed: Vec<Owed>,
}

impl SealedCopies {
    /// No copies (nothing new to seal).
    pub fn none() -> Self {
        Self {
            sent_at: 0,
            expire_secs: 0,
            after: None,
            theirs: Vec::new(),
            ours: Vec::new(),
            owed: Vec::new(),
        }
    }
}

/// A message's way out ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Every device of its recipient has a copy at the relay.
    Out(Unsent),
    /// It got in nowhere, for a reason ([`Unsent::failed`]) waiting does not cure.
    Failed(Unsent),
}

/// What became of a disappearing message that waited ([`History::renew_unsent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewed {
    /// It goes as it was sealed.
    No,
    /// Only typed again: nobody has it.
    Unsealed,
    /// Someone has it; what waited for the others is to be sealed again.
    TheRest,
}

/// No jitter or hold is this long: an envelope due later than this was queued under a clock
/// that has been set back since, and is due.
const MAX_WAIT_SECS: u64 = 600;

fn due(due_at: u64, now: u64) -> bool {
    due_at <= now || due_at > now.saturating_add(MAX_WAIT_SECS)
}

impl Unsent {
    /// What it says, in a line of text.
    pub fn text(&self) -> &str {
        match self.sticker {
            Some(_) => crate::sticker::LABEL,
            None => &self.body,
        }
    }

    /// Is `env` one of this message's copies to its recipient's devices?
    pub(super) fn carries(&self, env: &Envelope) -> bool {
        env.msg_id == self.msg_id
            && self.sealed.as_ref().is_some_and(|s| {
                let to = env.to.as_str();
                s.devices.iter().any(|(mailbox, _)| mailbox == to)
            })
    }

    /// Is `env` one of its copies to our own devices?
    pub(super) fn is_ours(&self, env: &Envelope) -> bool {
        self.sealed.as_ref().is_some_and(|s| {
            s.own
                .iter()
                .any(|(to, id)| to == env.to.as_str() && *id == env.msg_id)
        })
    }
}

impl History {
    /// Record a message the user just sent.
    pub fn queue_unsent(&mut self, mut m: Unsent) {
        if self.unsent_by_id(&m.msg_id).is_none() {
            m.epoch = m.epoch.or_else(|| self.list_of(&m.convo));
            self.unsent.push(m);
        }
    }

    /// Everything not out yet, in the order it was sent.
    pub fn unsent(&self) -> &[Unsent] {
        &self.unsent
    }

    /// A message by its id, if it is not out yet.
    pub fn unsent_by_id(&self, msg_id: &str) -> Option<&Unsent> {
        self.unsent.iter().find(|m| m.msg_id == msg_id)
    }

    pub(super) fn unsent_mut(&mut self, msg_id: &str) -> Option<&mut Unsent> {
        self.unsent.iter_mut().find(|m| m.msg_id == msg_id)
    }

    /// The messages of a conversation that are not in its thread yet (typed, not sealed), in
    /// the order they were sent: a thread shows them after everything else.
    pub fn unsealed<'a>(&'a self, convo: &'a str) -> impl Iterator<Item = &'a Unsent> + 'a {
        self.unsent
            .iter()
            .filter(move |m| m.convo == convo && m.sealed.is_none())
    }

    /// The conversations with something to send: `(conversation, is a group)`.
    pub fn unsent_convos(&self) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        for m in self.unsent.iter().filter(|m| m.failed.is_none()) {
            if !out.iter().any(|(c, _)| *c == m.convo) {
                out.push((m.convo.clone(), m.group));
            }
        }
        out
    }

    /// The next message of `convo` to seal.
    pub fn next_unsealed(&self, convo: &str) -> Option<&Unsent> {
        self.unsent
            .iter()
            .find(|m| m.convo == convo && m.sealed.is_none() && m.failed.is_none())
    }

    /// The sealed messages of `convo` still waiting to get in.
    pub fn sealed_unsent(&self, convo: &str) -> Vec<Unsent> {
        self.unsent
            .iter()
            .filter(|m| m.convo == convo && m.sealed.is_some() && m.failed.is_none())
            .cloned()
            .collect()
    }

    /// Record `msg_id` as sealed: in its thread, its copies in the outbox — those to our own
    /// devices due at `ours_due_at`. `sender` is our own key in a group thread. The caller
    /// writes the account and the history before it posts anything. (Out at once if there is
    /// nobody to send it to: a group everyone else has left.)
    pub fn seal_unsent(
        &mut self,
        msg_id: &str,
        sender: &str,
        copies: SealedCopies,
        ours_due_at: u64,
    ) -> Option<Settled> {
        let m = self.unsent_mut(msg_id)?;
        if m.sealed.is_some() {
            return None;
        }
        m.sealed = Some(Sealed {
            at: copies.sent_at,
            checked_at: copies.sent_at,
            expire_secs: copies.expire_secs,
            devices: copies
                .theirs
                .iter()
                .map(|(e, key)| (e.to.as_str().to_string(), key.clone()))
                .collect(),
            own: own_ids(&copies.ours),
            after: copies.after.clone(),
        });
        let mut m = m.clone();
        let (at, expire) = (copies.sent_at, Some(copies.expire_secs));
        if let Some(a) = m.attachment.as_mut() {
            a.ts = at;
        }
        match (m.group, m.attachment) {
            (false, None) => self.record_text(
                &m.convo,
                Direction::Outgoing,
                &m.msg_id,
                &m.body,
                at,
                m.reply,
                expire,
                Arrival::sent_here(at),
                m.sticker,
            ),
            (false, Some(a)) => {
                self.record_attachment(&m.convo, Direction::Outgoing, &m.msg_id, a, at, expire)
            }
            (true, None) => self.record_group_text(
                &m.convo,
                sender,
                &m.msg_id,
                &m.body,
                at,
                expire,
                m.reply,
                Arrival::sent_here(at),
                m.sticker,
            ),
            (true, Some(a)) => {
                self.record_group_attachment(&m.convo, sender, &m.msg_id, a, at, expire)
            }
        }
        if m.group {
            // (It alone: what came while it waited, nobody has seen.)
            self.mark_read(&m.convo, std::slice::from_ref(&m.msg_id));
            self.written_under(&m.convo, &m.msg_id, m.epoch);
        }
        if m.forwarded {
            if m.group {
                self.set_group_forwarded(&m.convo, &m.msg_id);
            } else {
                self.set_forwarded(&m.convo, &m.msg_id);
            }
        }
        self.sealed_for(msg_id, &copies);
        self.outbox_push(copies.theirs.into_iter().map(|(e, _)| e).collect(), 0);
        self.outbox_push(copies.ours, ours_due_at);
        self.owe(copies.owed);
        self.settle_unsent(msg_id)
    }

    /// Whoever there is a copy of `msg_id` for now is owed none (sealed again, or looked at
    /// again, once its device had keys).
    fn sealed_for(&mut self, msg_id: &str, copies: &SealedCopies) {
        for env in copies.theirs.iter().map(|(e, _)| e).chain(&copies.ours) {
            self.no_longer_owed(msg_id, env.to.as_str());
        }
    }

    /// The devices of `msg_id`'s recipient were compared at `now`: `gone` mailboxes are no
    /// longer theirs (or ours) and what waits for them is dropped; `added` are copies for
    /// devices it had none for. The message may be out by that.
    pub fn recheck_unsent(
        &mut self,
        msg_id: &str,
        gone: &[String],
        added: SealedCopies,
        ours_due_at: u64,
        now: u64,
    ) -> Option<Settled> {
        let m = self.unsent_mut(msg_id)?;
        let was = m.clone();
        let sealed = m.sealed.as_mut()?;
        sealed.checked_at = now;
        let left = |mailbox: &String| gone.contains(mailbox);
        // What is no longer theirs is neither waited for nor counted as reached.
        sealed.devices.retain(|(to, _)| !left(to));
        sealed.own.retain(|(to, _)| !left(to));
        m.posts.forget(gone);
        sealed.devices.extend(
            added
                .theirs
                .iter()
                .map(|(e, key)| (e.to.as_str().to_string(), key.clone())),
        );
        sealed.own.extend(own_ids(&added.ours));
        if !gone.is_empty() {
            self.outbox.retain(|i| {
                !(gone.iter().any(|to| to == i.envelope.to.as_str())
                    && (was.carries(&i.envelope) || was.is_ours(&i.envelope)))
            });
        }
        self.sealed_for(msg_id, &added);
        self.outbox_push(added.theirs.into_iter().map(|(e, _)| e).collect(), 0);
        self.outbox_push(added.ours, ours_due_at);
        self.owe(added.owed);
        self.settle_unsent(msg_id)
    }

    /// A copy of a waiting message, about to be posted at `now`, needs its recipient's
    /// devices compared first: the conversation to do it for, and whether it is a group.
    pub fn unsent_needs_check(&self, env: &Envelope, now: u64) -> Option<(String, bool)> {
        let m = self.unsent.iter().find(|m| m.carries(env))?;
        m.sealed
            .as_ref()
            .is_some_and(|s| s.needs_check(now))
            .then(|| (m.convo.clone(), m.group))
    }

    /// Do copies of `msg_id` still wait for its recipient's devices?
    pub fn unsent_copies_wait(&self, msg_id: &str) -> bool {
        self.unsent_by_id(msg_id)
            .is_some_and(|m| self.copies_wait(m))
    }

    fn copies_wait(&self, m: &Unsent) -> bool {
        self.outbox.iter().any(|i| m.carries(&i.envelope))
    }

    /// How many of its recipient's devices a sealed message is in at the relay for.
    fn copies_in(&self, m: &Unsent) -> usize {
        let Some(sealed) = &m.sealed else { return 0 };
        sealed
            .devices
            .iter()
            .filter(|(to, _)| {
                !self
                    .outbox
                    .iter()
                    .any(|i| i.envelope.to.as_str() == to && m.carries(&i.envelope))
            })
            .count()
    }

    /// Take `msg_id` off the list if nothing of it waits any more. Its copies to our own
    /// devices were held for that, if they were: they may go now.
    pub(super) fn settle_unsent(&mut self, msg_id: &str) -> Option<Settled> {
        let m = self.unsent_by_id(msg_id)?;
        if m.sealed.is_none() || self.copies_wait(m) {
            return None;
        }
        let m = m.clone();
        self.unsent.retain(|u| u.msg_id != m.msg_id);
        if m.group {
            for item in &mut self.outbox {
                if m.is_ours(&item.envelope) {
                    item.due_at = 0;
                }
            }
        }
        Some(Settled::Out(m))
    }

    /// What waits of `m` for its recipient, out of the outbox: they have it, or may. Our own
    /// other devices still get theirs — it is in the thread here.
    fn withdraw_theirs(&mut self, m: &Unsent) {
        self.outbox.retain(|i| !m.carries(&i.envelope));
    }

    /// Everything of `m` still in the outbox, out of it.
    fn withdraw_copies(&mut self, m: &Unsent) {
        self.outbox
            .retain(|i| !(m.carries(&i.envelope) || m.is_ours(&i.envelope)));
    }

    /// Take a sealed message back to only typed, as if it had not been sealed: its copies out
    /// of the outbox, itself out of the thread, in its place in the order of what is to be
    /// sent. Only for one that got in nowhere.
    pub fn unseal_unsent(&mut self, msg_id: &str) {
        let Some(m) = self.unsent_by_id(msg_id).cloned() else {
            return;
        };
        if m.sealed.is_none() {
            return;
        }
        self.withdraw_copies(&m);
        self.withdraw_changes_of(msg_id);
        if m.group {
            self.delete_from_group_thread(&m.convo, msg_id);
        } else {
            self.delete_from_thread(&m.convo, msg_id);
        }
        if let Some(m) = self.unsent_mut(msg_id) {
            m.sealed = None;
        }
    }

    /// Take what waits of `m` out of the outbox and off its list of copies: it has the devices
    /// it got in for, and could be sealed for the others again. `ours_too`: so with its copies
    /// to our own devices; else those still go.
    fn keep_what_got_in(&mut self, m: &Unsent, ours_too: bool) {
        let waiting: Vec<(String, String)> = self
            .outbox
            .iter()
            .filter(|i| m.carries(&i.envelope) || (ours_too && m.is_ours(&i.envelope)))
            .map(|i| {
                (
                    i.envelope.to.as_str().to_string(),
                    i.envelope.msg_id.clone(),
                )
            })
            .collect();
        if ours_too {
            self.withdraw_copies(m);
        } else {
            self.withdraw_theirs(m);
        }
        if let Some(sealed) = self.unsent_mut(&m.msg_id).and_then(|m| m.sealed.as_mut()) {
            sealed
                .devices
                .retain(|(to, _)| !waiting.iter().any(|(w, _)| w == to));
            sealed.own.retain(|own| !waiting.contains(own));
        }
    }

    /// [`unseal_unsent`](Self::unseal_unsent) a sealed message that got in nowhere; one that
    /// got in for some device is out: what is left of it is dropped. True if it is unsealed.
    pub(super) fn unseal_or_finish(&mut self, msg_id: &str) -> bool {
        let Some(m) = self.unsent_by_id(msg_id).cloned() else {
            return false;
        };
        if m.sealed.is_some() && self.copies_in(&m) > 0 {
            self.withdraw_theirs(&m);
            self.unsent.retain(|u| u.msg_id != m.msg_id);
            return false;
        }
        self.unseal_unsent(msg_id);
        true
    }

    /// A disappearing message that waited too long to go as it was sealed
    /// ([`Sealed::outlived`]) is sealed afresh, for everyone it has not reached: their time
    /// starts when it can go.
    pub fn renew_unsent(&mut self, msg_id: &str, now: u64) -> Renewed {
        let Some(m) = self
            .unsent_by_id(msg_id)
            .filter(|m| m.sealed.as_ref().is_some_and(|s| s.outlived(now)))
            .cloned()
        else {
            return Renewed::No;
        };
        if self.copies_in(&m) == 0 {
            self.unseal_unsent(msg_id);
            return Renewed::Unsealed;
        }
        self.keep_what_got_in(&m, true);
        let mut until = None;
        if let Some(sealed) = self.unsent_mut(msg_id).and_then(|m| m.sealed.as_mut()) {
            sealed.at = now;
            until = Some(now.saturating_add(sealed.expire_secs));
        }
        // Here it goes when the last of them loses it.
        let stored = if m.group {
            self.groups.get_mut(&m.convo).map(|g| &mut g.messages)
        } else {
            self.conversations
                .get_mut(&m.convo)
                .map(|c| &mut c.messages)
        };
        if let Some(stored) = stored.and_then(|t| t.iter_mut().find(|s| s.msg_id == m.msg_id)) {
            stored.delete_at = until;
        }
        Renewed::TheRest
    }

    /// Nothing of `convo` can go out, for a reason waiting does not cure: every message
    /// waiting there fails with `why`. One that already got in for some device of a contact is
    /// out: what is left of it is dropped. One that got in for some of a group fails all the
    /// same — the others do not have it, and nobody would know — but keeps what got in: sent
    /// again, it goes to the others. Returns the ids that failed.
    pub fn fail_unsent(&mut self, convo: &str, why: &str) -> Vec<String> {
        let waiting: Vec<Unsent> = self
            .unsent
            .iter()
            .filter(|m| m.convo == convo && m.failed.is_none())
            .cloned()
            .collect();
        let mut failed = Vec::new();
        for m in waiting {
            if !m.group && self.copies_in(&m) > 0 {
                self.unseal_or_finish(&m.msg_id);
                continue;
            }
            // (A group's copies to our own devices were waiting for its members'.)
            self.stop_unsent(&m, why, m.group);
            failed.push(m.msg_id);
        }
        failed
    }

    /// One message fails (see [`fail_unsent`](Self::fail_unsent) for a whole conversation).
    pub fn fail_one_unsent(&mut self, msg_id: &str, why: &str) {
        if let Some(m) = self.unsent_by_id(msg_id).cloned() {
            self.stop_unsent(&m, why, true);
        }
    }

    /// `m` fails with `why`, and no more of it goes. If a copy is at the relay, or may be — its
    /// post is out, or ended without an answer — the message stays as it was sealed, in its
    /// thread: deleting or editing it then reaches whoever has it, and sending it again seals
    /// it for whoever is not known to. Else it is only typed again.
    /// (`ours_too`: [`keep_what_got_in`](Self::keep_what_got_in).)
    fn stop_unsent(&mut self, m: &Unsent, why: &str, ours_too: bool) {
        let some = self.copies_in(m) > 0;
        let there = m.sealed.is_some() && (some || m.may_be_there());
        if there {
            self.keep_what_got_in(m, ours_too);
        } else {
            self.unseal_unsent(&m.msg_id);
        }
        if let Some(u) = self.unsent_mut(&m.msg_id) {
            u.failed = Some(match (there, m.group) {
                (false, _) => why.to_string(),
                (true, false) => format!("they may have got it all the same ({why})"),
                (true, true) if some => format!("only some of the group got it ({why})"),
                (true, true) => format!("some of the group may have got it ({why})"),
            });
        }
    }

    /// Send a failed message again, under the same id: after whatever else its conversation
    /// has to send. Returns the conversation and whether it is a group.
    pub fn retry_unsent(&mut self, msg_id: &str, now: u64) -> Option<(String, bool)> {
        let at = self
            .unsent
            .iter()
            .position(|m| m.msg_id == msg_id && m.failed.is_some())?;
        let mut m = self.unsent.remove(at);
        m.failed = None;
        m.typed_at = now;
        if let Some(sealed) = m.sealed.as_mut() {
            sealed.checked_at = 0; // who is still without it is found out first
        }
        let to = (m.convo.clone(), m.group);
        self.unsent.push(m);
        Some(to)
    }

    /// The user deleted a message: nothing more of it goes out. `None` if it was not waiting;
    /// otherwise whether a copy of it may have reached someone (a post that was cut off may
    /// have), so that deleting it for everyone still has to say so to them.
    pub fn cancel_unsent(&mut self, msg_id: &str) -> Option<bool> {
        let m = self.unsent_by_id(msg_id)?.clone();
        self.withdraw_copies(&m);
        self.unsent.retain(|u| u.msg_id != msg_id);
        Some(m.sealed.is_some() || (!m.group && m.may_be_there()))
    }

    /// The text of a message that is only typed, changed before anyone got it.
    pub fn edit_unsealed(&mut self, msg_id: &str, body: &str) -> bool {
        match self.unsent_mut(msg_id) {
            Some(m) if m.sealed.is_none() && m.attachment.is_none() && m.sticker.is_none() => {
                m.body = body.to_string();
                true
            }
            _ => false,
        }
    }

    /// The text of a message edited while its copies wait: they stay as they are, with the
    /// edit behind them; one sealed from here on (for a device linked since) has it already.
    pub(super) fn edit_sealed(&mut self, msg_id: &str, body: &str) {
        if let Some(m) = self.unsent_mut(msg_id) {
            m.body = body.to_string();
            m.sticker = None;
        }
    }

    /// A conversation is gone: so is what was to be sent there.
    pub(super) fn drop_unsent(&mut self, convo: &str) {
        let (gone, kept) = std::mem::take(&mut self.unsent)
            .into_iter()
            .partition(|m| m.convo == convo);
        self.unsent = kept;
        for m in &gone {
            self.withdraw_copies(m);
        }
    }

    /// A contact's accepted key changed from `old` to `new`, and what waited for them failed:
    /// it is in the conversation with the new key now, typed. (A copy that may have got to a
    /// device with the old key is of no use to one with the new.)
    pub fn move_unsent(&mut self, old: &str, new: &str) {
        for id in self.contact_unsent(old) {
            self.unseal_unsent(&id);
            if let Some(m) = self.unsent_mut(&id) {
                m.convo = new.to_string();
                m.posts = Posts::default();
                m.failed = Some("their security code had changed".into());
            }
        }
    }

    /// The ids of what is not out yet to the contact `peer`.
    pub(super) fn contact_unsent(&self, peer: &str) -> Vec<String> {
        self.unsent
            .iter()
            .filter(|m| m.convo == peer && !m.group)
            .map(|m| m.msg_id.clone())
            .collect()
    }

    /// `peer` says they have these messages: one that failed all the same did not.
    pub(super) fn received_after_all(&mut self, peer: &str, ids: &[&str]) {
        self.unsent.retain(|m| {
            let failed = m.failed.is_some() && m.sealed.is_some();
            !(failed && !m.group && m.convo == peer && ids.contains(&m.msg_id.as_str()))
        });
    }

    /// Is `msg_id` in its thread but not out yet?
    pub(super) fn still_sending(&self, msg_id: &str) -> bool {
        self.unsent
            .iter()
            .any(|m| m.msg_id == msg_id && m.sealed.is_some())
    }

    /// The messages in a thread that are not out: their time does not run out before they are.
    /// One that failed waits for the user, who may not have seen yet that it did; sent again,
    /// its time starts anew.
    pub(super) fn not_out_yet(&self) -> std::collections::HashSet<String> {
        self.unsent
            .iter()
            .filter(|m| m.sealed.is_some())
            .map(|m| m.msg_id.clone())
            .collect()
    }

    /// Forget failed messages that have disappeared from their thread.
    pub(super) fn reap_unsent(&mut self) {
        let gone: Vec<String> = self
            .unsent
            .iter()
            .filter(|m| {
                m.sealed.is_some()
                    && if m.group {
                        self.group_message(&m.convo, &m.msg_id).is_none()
                    } else {
                        self.message(&m.convo, &m.msg_id).is_none()
                    }
            })
            .map(|m| m.msg_id.clone())
            .collect();
        for id in gone {
            self.cancel_unsent(&id);
        }
    }

    /// The next envelope for `mailbox`: the first queued for it, if it is due.
    pub fn outbox_next(&self, mailbox: &str, now: u64) -> Option<Envelope> {
        self.outbox
            .iter()
            .find(|i| i.envelope.to.as_str() == mailbox)
            .filter(|i| due(i.due_at, now))
            .map(|i| i.envelope.clone())
    }

    /// For a lock: the run of `mailbox`'s envelopes that are due, oldest first, each with until
    /// when it may be posted without the history ([`AFTER_LOCK_SECS`]) — a disappearing
    /// message's copy only while so much of its time is left that it may go as it was sealed.
    pub fn outbox_ready(&self, mailbox: &str, now: u64) -> Vec<(Envelope, u64)> {
        let goes_stale = |env: &Envelope| {
            let m = self.unsent.iter().find(|m| m.carries(env))?;
            let sealed = m.sealed.as_ref().filter(|s| s.expire_secs > 0)?;
            Some(sealed.at.saturating_add(sealed.expire_secs / 4))
        };
        self.outbox
            .iter()
            .filter(|i| i.envelope.to.as_str() == mailbox)
            .take_while(|i| due(i.due_at, now))
            .map(|i| {
                let until = goes_stale(&i.envelope).unwrap_or(u64::MAX);
                (i.envelope.clone(), until.min(now + AFTER_LOCK_SECS))
            })
            .collect()
    }

    /// When the next envelope not due yet at the head of a mailbox's queue is.
    pub fn outbox_next_due(&self, now: u64) -> Option<u64> {
        let mut seen: Vec<&str> = Vec::new();
        let mut next: Option<u64> = None;
        for i in &self.outbox {
            let to = i.envelope.to.as_str();
            if seen.contains(&to) {
                continue;
            }
            seen.push(to);
            if !due(i.due_at, now) {
                next = Some(next.map_or(i.due_at, |n| n.min(i.due_at)));
            }
        }
        next
    }

    /// The mailboxes whose next envelope is due, in the order they were queued for.
    pub fn outbox_mailboxes_due(&self, now: u64) -> Vec<String> {
        let mut seen: Vec<&str> = Vec::new();
        let mut out = Vec::new();
        for i in &self.outbox {
            let to = i.envelope.to.as_str();
            if seen.contains(&to) {
                continue;
            }
            seen.push(to);
            if due(i.due_at, now) {
                out.push(to.to_string());
            }
        }
        out
    }

    /// The envelope with this mailbox and id, if it is still in the outbox.
    pub fn outbox_item(&self, mailbox: &str, id: &str) -> Option<Envelope> {
        self.outbox
            .iter()
            .find(|i| i.envelope.to.as_str() == mailbox && i.envelope.msg_id == id)
            .map(|i| i.envelope.clone())
    }

    /// How many envelopes are queued for `mailbox`, due or not.
    pub fn outbox_count(&self, mailbox: &str) -> usize {
        let its = |i: &&OutboxItem| i.envelope.to.as_str() == mailbox;
        self.outbox.iter().filter(its).count()
    }

    /// Everything queued for `mailbox`, due or not, oldest first.
    pub fn outbox_for(&self, mailbox: &str) -> Vec<Envelope> {
        self.outbox
            .iter()
            .filter(|i| i.envelope.to.as_str() == mailbox)
            .map(|i| i.envelope.clone())
            .collect()
    }

    /// Copies for `mailbox` (`None`: for any) that only sit out their delay are due now: it is
    /// over, or what is to follow them cannot wait. (One held until something else got in stays
    /// held.)
    pub fn outbox_hurry(&mut self, mailbox: Option<&str>, now: u64) {
        let soon = now.saturating_add(crate::multidevice::SELF_SYNC_MAX_JITTER_SECS);
        for i in &mut self.outbox {
            let theirs = mailbox.is_none_or(|m| i.envelope.to.as_str() == m);
            if theirs && i.due_at <= soon {
                i.due_at = 0;
            }
        }
    }

    /// How many envelopes the outbox holds.
    pub fn outbox_len(&self) -> usize {
        self.outbox.len()
    }

    /// How much the outbox holds: its envelopes, one that is large (a sticker's) counted for
    /// as many as it is as long as. It is written whole with the history each time.
    pub fn outbox_load(&self) -> usize {
        let weight = |i: &OutboxItem| 1 + i.envelope.ciphertext.len() / 8192;
        self.outbox.iter().map(weight).sum()
    }

    /// As if `secs` had passed since every waiting message was sealed and looked at.
    #[cfg(feature = "test-hooks")]
    pub fn age_unsent_for_tests(&mut self, secs: u64) {
        for sealed in self.unsent.iter_mut().filter_map(|m| m.sealed.as_mut()) {
            sealed.at -= secs;
            sealed.checked_at -= secs;
        }
    }

    /// How many sealed messages of `convo` wait.
    pub fn sealed_waiting(&self, convo: &str) -> usize {
        self.unsent
            .iter()
            .filter(|m| m.convo == convo && m.sealed.is_some() && m.failed.is_none())
            .count()
    }
}

fn own_ids(envelopes: &[Envelope]) -> Vec<(String, String)> {
    envelopes
        .iter()
        .map(|e| (e.to.as_str().to_string(), e.msg_id.clone()))
        .collect()
}
