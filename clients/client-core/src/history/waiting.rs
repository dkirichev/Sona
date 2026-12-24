//! What waits for a name to be looked up.
//!
//! An event from a device that nothing here attributes, but that gives a name known here, is
//! neither shown nor dropped before key transparency was asked whose device that is (the shell's
//! `attr_heal` asks). The relay has forgotten it by then: it is this device's to keep. So it is
//! part of the history, written with it, and a process that ends in the middle of a look finds
//! it again at the next unlock, in the order it came. What a look decides about it is written in
//! the same write that takes it off this list: it is applied once.
//!
//! It is kept as the payload it came in ([`ChatPayload`]), with the device whose session opened
//! it. Two things are not:
//! * the picture of a sticker, which is a file of the shell's like any other; here is which one
//!   it is ([`History::sticker_pictures`] counts it);
//! * the offer of a call: it has the key of the call's room, which never goes to the disk. It
//!   waits in memory, and is worth nothing after a restart.
//!
//! **What anybody can make us keep is bounded**, for one name and in all, with everything in it
//! counted. What goes first is the oldest of the device that takes the most room: one that
//! floods makes room for the others, though many together could crowd out one that wrote a lot.
//!
//! **How long it waits.** Only an answer ends it: the device is theirs, or it is not. It is asked
//! for again and again, and a relay that cannot be asked ends nothing, however long that lasts.
//! One that answers, and does not know the name, does after [`KEEP_SECS`]. (A message that was to
//! disappear by a time does so here as well, unseen.)

use std::sync::OnceLock;

use super::held::STICKER_ROOM;
use super::model::those_known;
use super::*;
use crate::wire::ChatPayload;

/// How much waits for one name, and in all: with the pictures of stickers. (A weekend of a
/// contact's new laptop is a few hundred messages, of some hundred bytes each.)
pub(super) const PER_NAME: usize = 2 * 1024 * 1024;
pub(super) const IN_ALL: usize = 8 * 1024 * 1024;
/// How long something waits for a name the relay does not know: as long as the relay would have
/// kept it for a device that is away.
pub(super) const KEEP_SECS: u64 = 30 * 24 * 3600;

/// An event that waits for a name to be looked up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Waiting {
    /// The name to ask about.
    name: String,
    /// The identity key of the device that sent it, as its session opened it.
    device: String,
    /// The id of the envelope, for a message that is known by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    msg_id: String,
    /// When it reached this device.
    at: u64,
    payload: ChatPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sticker: Option<StickerRef>,
    /// How much room it takes, once that was asked for. (It does not change.)
    #[serde(skip)]
    room: OnceLock<usize>,
}

/// The list as it is in the history's file.
pub(super) mod written {
    use super::*;
    use serde::{Deserializer, Serializer};

    fn goes(w: &&Waiting) -> bool {
        !w.payload.has_a_rooms_key()
    }

    pub(in crate::history) fn is_empty(all: &[Waiting]) -> bool {
        all.iter().find(goes).is_none()
    }

    pub(in crate::history) fn serialize<S: Serializer>(
        all: &[Waiting],
        to: S,
    ) -> Result<S::Ok, S::Error> {
        to.collect_seq(all.iter().filter(goes))
    }

    /// One of a kind this version does not know (a later one wrote it) is nothing here.
    pub(in crate::history) fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<Vec<Waiting>, D::Error> {
        those_known(from)
    }
}

impl Waiting {
    fn keep(name: &str, event: &InboundEvent, now: u64) -> Option<Self> {
        let msg_id = match event {
            InboundEvent::Message { msg_id, .. } | InboundEvent::Attachment { msg_id, .. } => {
                msg_id.clone()
            }
            _ => String::new(),
        };
        let sticker = match event {
            InboundEvent::Message { sticker, .. }
            | InboundEvent::SelfSentText { sticker, .. }
            | InboundEvent::ForwardedIncoming { sticker, .. } => sticker.as_ref(),
            _ => None,
        };
        Some(Self {
            name: name.to_string(),
            device: event.sender_identity_key().to_string(),
            msg_id,
            at: now,
            payload: ChatPayload::of_waiting(event)?,
            sticker: sticker.map(Sticker::reference),
            room: OnceLock::new(),
        })
    }

    /// The identity key of the device it is from.
    pub fn device(&self) -> &str {
        &self.device
    }

    /// When it came.
    pub fn since(&self) -> u64 {
        self.at
    }

    /// The sticker it shows, whose picture is not in [`event`](Self::event).
    pub fn sticker(&self) -> Option<&StickerRef> {
        self.sticker.as_ref()
    }

    /// The event as it came, but for a sticker's picture.
    pub fn event(&self) -> InboundEvent {
        let payload = self.payload.clone();
        payload.into_event(self.device.clone(), &self.msg_id)
    }

    /// Is this a message that was to have disappeared by now?
    fn is_over(&self, now: u64) -> bool {
        let (sent_at, expire_secs) = match &self.payload {
            ChatPayload::Text {
                ts, expire_secs, ..
            }
            | ChatPayload::SelfText {
                ts, expire_secs, ..
            }
            | ChatPayload::ForwardIncoming {
                ts, expire_secs, ..
            } => (*ts, *expire_secs),
            ChatPayload::File {
                attachment,
                expire_secs,
                ..
            }
            | ChatPayload::SelfFile {
                attachment,
                expire_secs,
                ..
            } => (attachment.ts, *expire_secs),
            _ => return false,
        };
        carried_delete_at(None, expire_secs, sent_at).is_some_and(|at| at <= now)
    }

    fn size(&self) -> usize {
        let written = || serde_json::to_vec(self).map_or(0, |written| written.len());
        let picture = self.sticker.as_ref().map_or(0, |_| STICKER_ROOM);
        *self.room.get_or_init(written) + picture
    }
}

impl History {
    /// Keep `event`, which came at `now`, until `name` was looked up. Returns how many others
    /// had to go for it: none, as a rule. (An event of a kind that never waits is not kept.)
    pub fn wait_for(&mut self, name: &str, event: &InboundEvent, now: u64) -> usize {
        self.waiting.extend(Waiting::keep(name, event, now));
        self.trim_waiting(Some(name), PER_NAME) + self.trim_waiting(None, IN_ALL)
    }

    /// A look left open whose these are: they wait on. If it was `answered`, and the answer said
    /// nothing, those that have waited too long are given up: how many.
    pub fn wait_on(&mut self, mut events: Vec<Waiting>, answered: bool, now: u64) -> usize {
        let before = events.len();
        events.retain(|w| !answered || now.saturating_sub(w.at) <= KEEP_SECS);
        let given_up = before - events.len();
        // Before what came since.
        self.waiting.splice(0..0, events);
        given_up
    }

    /// The names something waits for.
    pub fn names_waited_for(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for w in &self.waiting {
            if !names.contains(&w.name) {
                names.push(w.name.clone());
            }
        }
        names
    }

    /// What waits for `name`, in the order it came.
    pub fn waiting_for<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Waiting> {
        self.waiting.iter().filter(move |w| w.name == name)
    }

    /// Take what waits for `name` off the list: to be applied, or put back
    /// ([`wait_on`](Self::wait_on)), before anything is written.
    pub fn take_waiting(&mut self, name: &str) -> Vec<Waiting> {
        let all = std::mem::take(&mut self.waiting).into_iter();
        let (taken, rest) = all.partition(|w| w.name == name);
        self.waiting = rest;
        taken
    }

    /// Take away the messages whose time is up. Returns how many.
    pub(super) fn reap_waiting(&mut self, now: u64) -> usize {
        let before = self.waiting.len();
        self.waiting.retain(|w| !w.is_over(now));
        before - self.waiting.len()
    }

    /// Does the message `id` wait?
    pub(super) fn waits(&self, id: &str) -> bool {
        self.waiting.iter().any(|w| w.msg_id == id)
    }

    /// The stickers among what waits.
    pub(super) fn waiting_stickers(&self) -> impl Iterator<Item = &StickerRef> {
        self.waiting.iter().filter_map(|w| w.sticker.as_ref())
    }

    /// Have what waits for `name` (for any) take no more room than `most`.
    fn trim_waiting(&mut self, name: Option<&str>, most: usize) -> usize {
        let counts = |w: &Waiting| name.is_none_or(|name| w.name == name);
        let of = |all: &[Waiting]| -> usize {
            let sizes = all.iter().filter(|w| counts(w)).map(Waiting::size);
            sizes.sum()
        };
        let mut room = of(&self.waiting);
        let mut gone = 0;
        while room > most {
            let Some(at) = oldest_of_the_biggest(&self.waiting, counts) else {
                break;
            };
            room -= self.waiting.remove(at).size();
            gone += 1;
        }
        gone
    }
}

/// Where the oldest event is of the device that takes the most room among those that count.
fn oldest_of_the_biggest(all: &[Waiting], counts: impl Fn(&Waiting) -> bool) -> Option<usize> {
    let mut room: HashMap<&str, usize> = HashMap::new();
    for w in all.iter().filter(|w| counts(w)) {
        *room.entry(&w.device).or_default() += w.size();
    }
    let most = room.into_iter().map(|(device, bytes)| (bytes, device));
    let (_, biggest) = most.max()?;
    all.iter().position(|w| counts(w) && w.device == biggest)
}
