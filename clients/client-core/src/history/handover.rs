//! What a device that is being linked gets of the chats, in parts.
//!
//! The history of a few years is tens of megabytes. As one piece it froze the device that sent
//! it, showed nothing on the new one until all of it was there, and past what the relay takes in
//! one piece it never came at all. So it goes in parts: the first has the people, the groups, the
//! settings and the last messages of every chat, and is on the screen within a second or two; the
//! older messages follow, the newest first. Each part is complete in itself, so either device may
//! lose its network or be closed between any two of them.
//!
//! The parts of one export are a **run**. The primary makes a run from one state of its history.
//! If it is closed before the last part is out it begins another, with the next number, rather
//! than remember where it was: taking a part twice changes nothing, and what was half done stays
//! good. The new device follows the numbers ([`Taking::where_to_look`]).
//!
//! What reached only the primary between the export and the new device's first word is made up
//! for by one more, short run a minute after that word ([`What::New`]): the last messages again,
//! with their marks as they are then.
//!
//! The parts are sealed under a key of their own, made by the primary and given to the new
//! device in the one piece that takes the account's password to open (`multidevice::handover`,
//! docs/MULTI_DEVICE.md §6). Both keep it: with it a linked device can ask for its chats again
//! without a password being typed on the other one.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;
use crate::types::OneTimeKeys;

pub use super::taking::{Asked, Taking};

/// How many of the last messages of every chat come first.
const FIRST_OF_EACH: usize = 40;
/// Bytes of messages in the first part, and (more than that on a slow line is a long wait
/// without a sign of life) in every other.
const FIRST_BYTES: usize = 1024 * 1024;
const PART_BYTES: usize = 4 * 1024 * 1024;
/// Parts are not made smaller than this for a relay that will not take them.
const LEAST_BYTES: usize = 64 * 1024;
/// So many stickers' pictures in a part (each is a file to be written on the new device).
const STICKERS_AT_ONCE: usize = 48;
/// So many messages of one chat before the next chat has its turn.
const STRETCH: usize = 200;
/// The short run comes so long after the new device was first heard from: whoever wrote to the
/// account until then has learned of it (a sender uses a device list for ten seconds).
const NEWS_AFTER_SECS: u64 = 60;
/// It goes back so far before the export, for clocks that differ.
const NEWS_MARGIN_SECS: u64 = 3600;
/// A device that was approved and never said a word is taken out of the list again. Not before
/// what it needs to finish is gone from the relay (seven days): until then its owner may come
/// back to it any time.
const UNOPENED_SECS: u64 = 7 * 86_400;
/// One older than 0.1.76 left no keys, so nobody can write to it until then. A day, to finish it.
const UNOPENED_KEYLESS_SECS: u64 = 86_400;

/// What a run brings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    /// Everything.
    All,
    /// The last messages of every chat, and all since then (unix seconds).
    New(u64),
    /// Only what came since then, and whom and which groups it is from: for a device that was let
    /// in and has not shown that it knows the password.
    Missed(u64),
}

/// A piece that waits to be put on the relay: where, and what (sealed, base64).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub id: String,
    pub sealed: String,
}

/// The primary's side: a device it linked, and what it still has to give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handing {
    /// The device's identity key.
    pub device: String,
    /// What the parts are sealed under (base64).
    pub(crate) key: String,
    /// The next run's number.
    pub(crate) run: u32,
    /// What is to be given to it still, and not before when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) due: Option<(What, u64)>,
    /// What opens the parts for it, until that is on the relay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) opens: Vec<Piece>,
    /// When it was first heard from since it was linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) heard: Option<u64>,
    /// When the last whole export was made.
    #[serde(default)]
    pub(crate) made: u64,
    /// Bytes in a part, if the relay (or what is in front of it) would not take the usual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) most: Option<usize>,
    /// Its first one-time keys, until they are on the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) keys: Option<OneTimeKeys>,
    /// When it was approved. (Of one that an older version approved: when it was seen first.)
    #[serde(default)]
    pub(crate) since: u64,
    /// The `key` is only for what it missed: it came without the password, so having it shows
    /// nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unproven: bool,
}

/// One part, as it is sealed.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Part {
    pub run: u32,
    pub n: u32,
    /// Is the run everything there is, or only the last of it?
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub last: bool,
    /// Messages in this part and those before it, and in the run.
    #[serde(default)]
    pub sent: u64,
    #[serde(default)]
    pub total: u64,
    /// The people, the groups and the settings: a history without its messages and pictures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<Box<History>>,
    /// Messages by chat, each a stretch without a gap.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) chats: BTreeMap<String, Vec<StoredMessage>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) groups: BTreeMap<String, Vec<StoredMessage>>,
    /// Profile pictures, by the contact as `base` has them, and by group.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) faces: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) group_faces: BTreeMap<String, String>,
    /// The last message that was read in each chat and group.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) read: BTreeMap<String, String>,
    /// Pictures of stickers that messages of this part or an earlier one show, and of the
    /// user's own. (They are files beside the history: whoever takes the part keeps them.)
    #[serde(
        default,
        deserialize_with = "crate::sticker::lenient_all",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub stickers: Vec<Sticker>,
    /// The user's own stickers, the last one first: each has its picture here or had it before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mine: Vec<StickerRef>,
}

/// The rest of one chat.
struct Rest {
    id: String,
    group: bool,
    messages: Vec<StoredMessage>,
}

impl Rest {
    fn last_at(&self) -> u64 {
        self.messages.last().map_or(0, |m| m.sent_at)
    }

    /// The last `most` of what is left, as far as `room` goes; at least one if `one`.
    fn take(&mut self, most: usize, room: &mut usize, one: bool) -> Vec<StoredMessage> {
        let mut from = self.messages.len();
        while from > 0 && self.messages.len() - from < most {
            let size = size_of(&self.messages[from - 1]);
            if size > *room && !(one && from == self.messages.len()) {
                break;
            }
            *room = room.saturating_sub(size);
            from -= 1;
        }
        self.messages.split_off(from)
    }
}

fn size_of(m: &StoredMessage) -> usize {
    serde_json::to_vec(m).map_or(0, |v| v.len() + 1)
}

/// A run being made: one state of the history, given out part by part.
pub struct Run {
    pub(crate) key: String,
    pub(crate) run: u32,
    pub(crate) what: What,
    pub(crate) opens: Vec<Piece>,
    /// When its state was read.
    pub(crate) made: u64,
    /// Bytes in a part.
    most: usize,
    n: u32,
    sent: u64,
    total: u64,
    base: Option<Box<History>>,
    /// The chat with the newest message last.
    rest: Vec<Rest>,
    /// Pictures: of a group or a contact, whose, and the picture. The smallest last.
    faces: Vec<(bool, String, String)>,
    read: BTreeMap<String, String>,
    /// Stickers whose pictures are still to go out: those of messages, and the user's own (the
    /// next one last). And those that went.
    shown: Vec<StickerRef>,
    mine: Vec<StickerRef>,
    pictured: HashSet<String>,
    done: bool,
}

/// Where the pictures of stickers are.
pub type PictureOf<'a> = &'a dyn Fn(&StickerRef) -> Option<Arc<Sticker>>;

impl Run {
    /// The user's own stickers go along too, in the order they are shown.
    pub fn with_own_stickers(&mut self, mine: Vec<StickerRef>) {
        if self.what == What::All {
            self.mine = mine;
        }
    }

    /// The stickers of `some` that did not go out yet are to.
    fn note_stickers(&mut self, some: &[StoredMessage]) {
        let since = match self.what {
            What::All => 0,
            What::New(since) => since.saturating_sub(NEWS_MARGIN_SECS),
            What::Missed(since) => since,
        };
        let new = |m: &&StoredMessage| m.sent_at.max(m.received_at) >= since;
        for s in some.iter().filter(new).filter_map(|m| m.sticker.as_ref()) {
            if self.pictured.insert(s.hash.clone()) {
                self.shown.push(s.clone());
            }
        }
    }

    /// Pictures of stickers, as many as there is room for.
    fn put_stickers(&mut self, part: &mut Part, room: &mut usize, picture: PictureOf<'_>) {
        while let Some(next) = self.shown.last().or(self.mine.last()).cloned() {
            if part.stickers.len() >= STICKERS_AT_ONCE {
                return;
            }
            let own = self.shown.is_empty();
            if !own || !self.pictured.contains(&next.hash) {
                // (One that is not here does not hold up the others.)
                if let Some(sticker) = picture(&next) {
                    let size = sticker.webp.len().div_ceil(3) * 4 + 60;
                    // (Nor does one that no part of this size has room for.)
                    if size <= self.most {
                        let Some(left) = room.checked_sub(size) else {
                            return;
                        };
                        *room = left;
                        self.pictured.insert(next.hash.clone());
                        part.stickers.push((*sticker).clone());
                    }
                }
            }
            if own {
                self.mine.pop();
                if self.pictured.contains(&next.hash) {
                    part.mine.push(next);
                }
            } else {
                self.shown.pop();
            }
        }
    }

    /// Messages given out so far, and in all.
    pub fn progress(&self) -> (u64, u64) {
        (self.sent, self.total)
    }

    /// The next part, or `None` after the last.
    pub fn next_part(&mut self, picture: PictureOf<'_>) -> Option<Part> {
        if self.done {
            return None;
        }
        let mut part = Part {
            run: self.run,
            n: self.n,
            whole: self.what == What::All,
            total: self.total,
            base: self.base.take(),
            read: std::mem::take(&mut self.read),
            ..Part::default()
        };
        let first = self.n == 0;
        let mut room = if first {
            self.most.min(FIRST_BYTES)
        } else {
            self.most
        };
        // The pictures of the people belong to the first look, as long as they are few.
        let mut faces = if first { room / 2 } else { room };
        while let Some((group, id, face)) = self.faces.pop_if(|f| f.2.len() <= faces) {
            faces -= face.len();
            room = room.saturating_sub(face.len());
            let into = if group {
                &mut part.group_faces
            } else {
                &mut part.faces
            };
            into.insert(id, face);
        }
        if !first && part.faces.is_empty() && part.group_faces.is_empty() {
            // Too large for the parts this relay takes: they come again with the next profile.
            self.faces.clear();
        }
        let mut some = room / 2;
        room -= some;
        self.put_stickers(&mut part, &mut some, picture);
        room += some;
        let mut chats: HashMap<(bool, String), Vec<Vec<StoredMessage>>> = HashMap::new();
        if first {
            for r in self.rest.iter_mut().rev() {
                let some = r.take(FIRST_OF_EACH, &mut room, false);
                chats.entry((r.group, r.id.clone())).or_default().push(some);
            }
        }
        if !first || self.rest_fits(room) {
            let mut one = true;
            self.sort();
            while let Some(r) = self.rest.last_mut() {
                let some = r.take(STRETCH, &mut room, std::mem::take(&mut one));
                if some.is_empty() {
                    break;
                }
                chats.entry((r.group, r.id.clone())).or_default().push(some);
                self.sort();
            }
        }
        self.sort();
        for ((group, id), stretches) in chats {
            let all: Vec<StoredMessage> = stretches.into_iter().rev().flatten().collect();
            if all.is_empty() {
                continue;
            }
            self.note_stickers(&all);
            self.sent += all.len() as u64;
            let into = if group {
                &mut part.groups
            } else {
                &mut part.chats
            };
            into.insert(id, all);
        }
        part.sent = self.sent;
        self.put_stickers(&mut part, &mut room, picture);
        let pictures = self.faces.len() + self.shown.len() + self.mine.len();
        self.done = self.rest.is_empty() && pictures == 0;
        part.last = self.done;
        self.n += 1;
        Some(part)
    }

    /// Is all that is left so little that the first part can have it as well?
    fn rest_fits(&self, mut room: usize) -> bool {
        let mut left = self.rest.iter().flat_map(|r| &r.messages);
        left.all(|m| match room.checked_sub(size_of(m)) {
            Some(less) => {
                room = less;
                true
            }
            None => false,
        })
    }

    fn sort(&mut self) {
        self.rest.retain(|r| !r.messages.is_empty());
        self.rest.sort_by_key(Rest::last_at);
    }
}

/// What was missed is given to a device that has no key only as far back as this.
const MISSED_AT_MOST_SECS: u64 = 365 * 24 * 3600;

/// Primary.
impl History {
    /// This device linked `device`, and has everything to give it: `opens` gives it the `key`
    /// to that. Doing it again for the same device begins afresh.
    pub(crate) fn hand_over_to(&mut self, device: &str, key: String, opens: Vec<Piece>, now: u64) {
        self.expect_linked(device, now);
        if let Some(h) = self.handing.last_mut() {
            (h.key, h.opens, h.due) = (key, opens, Some((What::All, 0)));
        }
    }

    /// This device linked `device`: it is to be heard from. (That is all, if it is older than
    /// 0.1.76 and got everything in one piece.)
    pub fn expect_linked(&mut self, device: &str, now: u64) {
        // (Approved twice, and already there the first time.)
        let earlier = self.handing.iter().find(|h| h.device == device);
        let heard = earlier.and_then(|h| h.heard);
        self.handing.retain(|h| h.device != device);
        self.handing.push(Handing {
            device: device.to_string(),
            key: String::new(),
            run: 0,
            due: None,
            opens: Vec::new(),
            heard,
            made: 0,
            most: None,
            keys: None,
            since: now,
            unproven: false,
        });
    }

    /// (Primary) The key that `device` got with the password, if it has one.
    pub(crate) fn key_shared_with(&self, device: &str) -> Option<&str> {
        let theirs = self.handing.iter().find(|h| h.device == device)?;
        (!theirs.key.is_empty() && !theirs.unproven).then_some(&theirs.key)
    }

    /// (Primary) Our other devices that were not approved by this version, or not by this device,
    /// are known from now on: what comes from here on they may ask for if they miss it.
    pub fn know_linked(&mut self, now: u64) {
        if !self.is_primary_device() {
            return;
        }
        let me = self.self_primary_key.as_deref();
        let lists = self.contact_rosters.values();
        let ours = lists.filter(|r| Some(r.primary_key.as_str()) == me);
        let ours = ours.flat_map(|r| &r.devices).map(|d| &d.identity_key);
        let new = |key: &&String| {
            Some(key.as_str()) != me && self.handing.iter().all(|h| h.device != **key)
        };
        let new: HashSet<String> = ours.filter(new).cloned().collect();
        for device in new {
            self.expect_linked(&device, now);
            if let Some(h) = self.handing.last_mut() {
                h.heard = Some(now); // (It is in use.)
            }
        }
    }

    /// Its first keys did not get to the relay yet.
    pub fn keys_to_stock(&mut self, device: &str, keys: OneTimeKeys) {
        if let Some(h) = self.handing.iter_mut().find(|h| h.device == device) {
            h.keys = Some(keys);
        }
    }

    /// The next device whose keys are to be put on the relay, and those.
    pub fn next_to_stock(&self) -> Option<(String, OneTimeKeys)> {
        let mut to = self.handing.iter();
        to.find_map(|h| Some((h.device.clone(), h.keys.clone()?)))
    }

    /// They are there, or never will be.
    pub fn stocked(&mut self, device: &str) {
        for h in self.handing.iter_mut().filter(|h| h.device == device) {
            h.keys = None;
        }
    }

    /// The devices (by id) that were approved here so long ago that nobody will finish linking
    /// them, and never said a word. To be asked only when all that waited for this device is read.
    /// Each with whether it left no keys: one that has some at the relay was finished after all.
    pub fn never_opened(&self, now: u64) -> Vec<(String, bool)> {
        if !self.is_primary_device() {
            return Vec::new();
        }
        let given_up = |h: &&Handing| {
            let wait = if h.key.is_empty() {
                UNOPENED_KEYLESS_SECS
            } else {
                UNOPENED_SECS
            };
            h.heard.is_none() && h.since > 0 && now >= h.since + wait
        };
        let mut listed = self.contact_rosters.values();
        let Some(ours) = listed.find(|r| Some(&r.primary_key) == self.self_primary_key.as_ref())
        else {
            return Vec::new();
        };
        let id = |h: &Handing| {
            let mut ours = ours.devices.iter();
            let it = ours.find(|d| d.identity_key == h.device)?;
            Some((it.device_id.clone(), h.key.is_empty()))
        };
        self.handing
            .iter()
            .filter(given_up)
            .filter_map(id)
            .collect()
    }

    /// `device` does not get anything (its linking came to nothing).
    pub fn hand_nothing_to(&mut self, device: &str) {
        self.handing.retain(|h| h.device != device);
    }

    /// The devices that are no longer ours, or were never listed, get nothing.
    pub fn hand_only_to_ours(&mut self) {
        if self.handing.is_empty() {
            return;
        }
        let mut handing = std::mem::take(&mut self.handing);
        // (A linked device gives something to its primary only, and that is what it missed.)
        let ours = |h: &Handing| {
            self.is_own_device(&h.device)
                && (self.is_primary_device() || self.self_primary_key() == Some(&h.device))
        };
        handing.retain(ours);
        self.handing = handing;
    }

    /// Something came from the device `key`. If it is one that was just linked, what it missed
    /// meanwhile is put down to be given to it, and true.
    pub fn heard_from_linked(&mut self, key: &str, now: u64) -> bool {
        let new = |h: &&mut Handing| h.device == key && h.heard.is_none();
        let Some(h) = self.handing.iter_mut().find(new) else {
            return false;
        };
        h.heard = Some(now);
        // (One that got everything in one piece has no key: nothing can be sealed for it.)
        if h.due.is_none() && !h.key.is_empty() {
            h.due = Some((What::New(h.made), now + NEWS_AFTER_SECS));
        }
        true
    }

    /// Our device `device` asks for its chats again, to be sealed under `key`, and shows that it
    /// has the key it got when it was linked. False if it does not: then a password decides.
    ///
    /// What came since it was approved was sent to it like to all of our devices, so if it only
    /// missed that (`since`) it needs no key: a device linked by an older version has none, and one
    /// whose last request was lost has another than is known here. And a linked device gives its
    /// primary what is new, a year back at most.
    pub(crate) fn handover_asked(
        &mut self,
        device: &str,
        shown: impl Fn(&str) -> bool,
        key: &str,
        since: Option<u64>,
        now: u64,
    ) -> bool {
        let from_primary = self.self_primary_key() == Some(device);
        if !self.is_own_device(device) || !(self.is_primary_device() || from_primary) {
            return false;
        }
        if from_primary && self.handing.iter().all(|h| h.device != device) {
            self.expect_linked(device, now);
        }
        let Some(h) = self.handing.iter_mut().find(|h| h.device == device) else {
            return false;
        };
        let keyless = h.key.is_empty() || h.unproven || !shown(&h.key);
        let what = match since {
            Some(since) if from_primary => {
                What::New(since.max(now.saturating_sub(MISSED_AT_MOST_SECS)))
            }
            Some(since) if keyless => What::Missed(since.max(h.since)),
            _ if from_primary || keyless => return false,
            _ => since.map_or(What::All, What::New),
        };
        h.unproven = from_primary || keyless;
        h.heard.get_or_insert(now);
        (h.key, h.run, h.due) = (key.to_string(), 0, Some((what, 0)));
        h.opens.clear();
        true
    }

    /// When the next run is due, if any is.
    pub fn handover_due(&self) -> Option<u64> {
        self.handing.iter().filter_map(|h| Some(h.due?.1)).min()
    }

    /// Begin a run that is due: its number is taken (to be on the disk before the first part is
    /// on the relay: a number is used once), and it holds the history as it is now.
    pub fn begin_handover(&mut self, now: u64) -> Option<Run> {
        let due = |h: &Handing| h.due.is_some_and(|(_, at)| at <= now);
        let i = self.handing.iter().position(due)?;
        let h = &mut self.handing[i];
        let (what, _) = h.due?;
        let run = h.run;
        h.run += 1;
        let (key, opens) = (h.key.clone(), h.opens.clone());
        let most = h.most.unwrap_or(PART_BYTES);
        let mut run = self.run_of(what, run, key, opens, now);
        run.most = most;
        Some(run)
    }

    fn run_of(&self, what: What, run: u32, key: String, opens: Vec<Piece>, now: u64) -> Run {
        let mut base = self.shared();
        let mut rest = Vec::new();
        let mut faces = Vec::new();
        let mut read = BTreeMap::new();
        let mut put = |id: &str, group: bool, messages: &mut Vec<StoredMessage>| {
            let mut messages = std::mem::take(messages);
            // (Not a line like "Missed call": it is no message, and those above it may be new.)
            let seen = |m: &&StoredMessage| {
                m.direction == Direction::Incoming && m.seen_receipted && !m.system
            };
            if let Some(m) = messages.iter().rev().find(seen) {
                read.insert(id.to_string(), m.msg_id.clone());
            }
            if let What::New(since) = what {
                let since = since.saturating_sub(NEWS_MARGIN_SECS);
                let new = |m: &StoredMessage| m.sent_at.max(m.received_at) >= since;
                let from = messages.iter().position(new).unwrap_or(messages.len());
                let last = messages.len().saturating_sub(FIRST_OF_EACH);
                messages.drain(..from.min(last));
            }
            if let What::Missed(since) = what {
                messages.retain(|m| m.sent_at.max(m.received_at) >= since);
            }
            let id = id.to_string();
            if !messages.is_empty() {
                rest.push(Rest {
                    id,
                    group,
                    messages,
                });
            }
        };
        for (peer, c) in base.conversations.iter_mut() {
            put(peer, false, &mut c.messages);
        }
        // The short run has only the pictures of groups that are new.
        let goes = |set: &SetTimes| match (what, &set.picture) {
            (What::All, _) => true,
            (What::New(since), Some(set)) => set.at / 1000 + NEWS_MARGIN_SECS >= since,
            (What::New(_), None) | (What::Missed(_), _) => false,
        };
        for (id, g) in base.groups.iter_mut() {
            put(id, true, &mut g.messages);
            let Some(face) = g.avatar.take() else {
                continue;
            };
            if goes(&g.set) {
                faces.push((true, id.clone(), face));
            } else {
                // (Nothing is said of a picture that does not go along: it is not removed.)
                g.set.picture = None;
            }
        }
        for (name, pin) in base.contacts.iter_mut() {
            if let Some(face) = pin.avatar.take().filter(|_| what == What::All) {
                faces.push((false, name.clone(), face));
            }
        }
        if let What::Missed(_) = what {
            base = base.only_with(&rest.iter().map(|r| r.id.as_str()).collect());
            read.retain(|id, _| rest.iter().any(|r| r.id == *id));
        }
        faces.sort_by_key(|f| std::cmp::Reverse(f.2.len()));
        let total = rest.iter().map(|r| r.messages.len() as u64).sum();
        let mut run = Run {
            key,
            run,
            what,
            opens,
            made: now,
            most: PART_BYTES,
            n: 0,
            sent: 0,
            total,
            base: Some(Box::new(base)),
            rest,
            faces,
            read,
            shown: Vec::new(),
            mine: Vec::new(),
            pictured: HashSet::new(),
            done: false,
        };
        run.sort();
        run
    }

    /// The contacts and groups that `these` chats are with, and nothing else.
    fn only_with(mut self, these: &HashSet<&str>) -> Self {
        self.contacts
            .retain(|_, p| these.contains(p.identity_key.as_str()));
        self.groups.retain(|id, _| these.contains(id.as_str()));
        self.conversations
            .retain(|peer, _| these.contains(peer.as_str()));
        Self {
            contacts: self.contacts,
            groups: self.groups,
            conversations: self.conversations,
            ..Self::default()
        }
    }

    /// [`export_plaintext`](Self::export_plaintext) for a device that takes it in one piece, of
    /// `most` bytes: if it is more, without the oldest messages (and without the pictures of
    /// people and groups, if those are what is large: they come again with the next profile).
    pub fn export_within(&self, most: usize) -> Vec<u8> {
        let all = self.export_plaintext();
        if all.len() <= most {
            return all;
        }
        let mut shared = self.shared();
        let mut each: Vec<(u64, usize)> = Vec::new();
        {
            let chats = shared.conversations.values().map(|c| &c.messages);
            let groups = shared.groups.values().map(|g| &g.messages);
            for m in chats.chain(groups).flatten() {
                each.push((m.sent_at, size_of(m)));
            }
        }
        let messages: usize = each.iter().map(|(_, size)| size).sum();
        let mut around = all.len().saturating_sub(messages);
        if around > most / 2 {
            shared.contacts.values_mut().for_each(|p| p.avatar = None);
            shared.groups.values_mut().for_each(|g| g.avatar = None);
            around = serde_json::to_vec(&shared).map_or(around, |v| v.len()) - messages;
        }
        each.sort_unstable_by(|a, b| b.cmp(a));
        let mut room = most.saturating_sub(around);
        let mut from = u64::MAX;
        for (at, size) in each {
            let Some(left) = room.checked_sub(size) else {
                break;
            };
            (room, from) = (left, at);
        }
        // (All of one second go or stay: those at the edge go.)
        let keep = |m: &StoredMessage| m.sent_at > from;
        let chats = shared.conversations.values_mut().map(|c| &mut c.messages);
        let groups = shared.groups.values_mut().map(|g| &mut g.messages);
        chats.chain(groups).for_each(|thread| thread.retain(keep));
        serde_json::to_vec(&shared).expect("History serializes")
    }

    /// What opens the parts for the device is on the relay.
    pub fn handover_opened(&mut self, run: &Run) {
        for h in self.handing.iter_mut().filter(|h| h.key == run.key) {
            h.opens.clear();
        }
    }

    /// The last part of `run` is on the relay.
    pub fn handover_out(&mut self, run: &Run) {
        let same = |h: &&mut Handing| h.key == run.key;
        let Some(h) = self.handing.iter_mut().find(same) else {
            return;
        };
        if h.due.is_some_and(|(what, _)| what == run.what) {
            h.due = None;
        }
        if run.what == What::All {
            h.made = run.made;
            if let Some(heard) = h.heard {
                h.due = Some((What::New(h.made), heard + NEWS_AFTER_SECS));
            }
        }
    }

    /// The relay did not take a part of `run` for its size: another run is due, of smaller ones.
    /// False if they are small already.
    pub fn handover_in_smaller_parts(&mut self, run: &Run) -> bool {
        let same = |h: &&mut Handing| h.key == run.key;
        let smaller = run.most / 4;
        match self.handing.iter_mut().find(same) {
            Some(h) if smaller >= LEAST_BYTES => h.most = Some(smaller),
            _ => return false,
        }
        true
    }

    /// Is `run` still wanted (the device is ours, and did not ask for another meanwhile)?
    pub fn handover_wanted(&self, run: &Run) -> bool {
        let mut same = self.handing.iter().filter(|h| h.key == run.key);
        same.any(|h| h.due.is_some() && self.is_own_device(&h.device))
    }

    /// How a device that was linked here is doing, for the list of devices.
    pub fn handing_to(&self, device: &str) -> Option<HandingState> {
        let h = self.handing.iter().find(|h| h.device == device)?;
        match (h.due, h.heard) {
            (Some((What::All, _)), _) => Some(HandingState::Sending),
            (_, None) => Some(HandingState::Waiting),
            _ => None,
        }
    }
}

/// What the primary shows of a device it linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandingState {
    /// Its chats are being sent.
    Sending,
    /// They are out, and it has not been heard from.
    Waiting,
}

impl Part {
    /// The people, groups and settings, if they are in this part.
    pub(crate) fn base(&self) -> Option<&History> {
        self.base.as_deref()
    }
}
