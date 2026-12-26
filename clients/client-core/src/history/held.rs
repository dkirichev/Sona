//! What a device nobody has placed yet sends to a group.
//!
//! A group event names no account, only the device it came from, as its ratchet session knows
//! it. A device that speaks for no member here ([`History::member_speaking`]) may be a
//! stranger's, or a member's that was linked since we last looked at that member. So the event
//! is neither shown nor dropped: it waits, bounded, and what is found out about its device
//! decides.
//!
//! * **An epoch lets somebody in** ([`History::adopt_group_epoch`]): what the new member wrote
//!   in the last minutes is shown (their first message and the epoch travel apart). Nothing
//!   older: somebody who was out of the group for a while does not bring that time along.
//! * **A look** ([`History::next_look`], [`History::conclude_look`]): the devices of *every*
//!   member are asked of key transparency, and only then is anything concluded, because a
//!   second member may list the same device. What turned out to be a member's is applied now,
//!   as it would have been when it came; what is still nobody's keeps
//!   [`HELD_GROUP_CONTENT_TTL_SECS`] from its arrival. Until a look has concluded, it keeps
//!   [`HELD_GROUP_CONTENT_UNKNOWN_TTL_SECS`]: being offline is no answer.
//!
//! What is done to a waiting message (an edit, a deletion, a reaction, a pin) waits behind it,
//! whoever does it: applied before, it would find nothing, and a deleted message would then be
//! shown.
//!
//! What was looked for, and when to look next, is in memory only: after a restart whatever
//! still waits is looked for again.

use std::time::{Duration, Instant};

use super::*;

/// The pause after a look that released nothing, doubled each time up to the longest.
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(300);

/// What the picture of a sticker that waits is counted for: the most one may have.
pub(super) const STICKER_ROOM: usize = 24_000;

/// What key transparency answered for one name.
type Resolved = (
    crate::multidevice::ResolvedDevices,
    crate::multidevice::RosterUpdate,
);

/// A setting of a group's that a waiting change may be older than by now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AnySetting {
    Name,
    Timer,
    Avatar,
    Pin(String),
}

/// The looks made for waiting group events. In memory only.
#[derive(Debug, Clone, Default)]
pub(super) struct Looks {
    /// Devices a complete look placed with no member: group, device, when.
    nobodys: Vec<(String, String, u64)>,
    pause: Duration,
    not_before: Option<Instant>,
    /// How often in a row a look at a group got no answer: another group goes first then.
    unanswered: HashMap<String, u32>,
}

/// A look to make: the names to ask key transparency for.
#[derive(Debug, Clone)]
pub struct Look {
    pub group_id: String,
    pub names: Vec<String>,
    /// Not before this long from now.
    pub wait: Duration,
    /// The group's members, as listed.
    members: Vec<GroupMember>,
    /// The devices it is about. One that writes only after the look began may have been linked
    /// since the answers were given: it takes another look.
    devices: Vec<String>,
}

/// The group and the message `event` is about, if it is one that waits while its device is
/// nobody's.
fn group_event(event: &InboundEvent) -> Option<(&str, Option<&str>)> {
    match event {
        InboundEvent::GroupMessage { group_id, .. }
        | InboundEvent::GroupAttachment { group_id, .. }
        | InboundEvent::GroupRenamed { group_id, .. }
        | InboundEvent::GroupMemberLeft { group_id, .. }
        | InboundEvent::GroupTimerUpdate { group_id, .. }
        | InboundEvent::GroupAvatarUpdate { group_id, .. } => Some((group_id, None)),
        InboundEvent::GroupMessageEdited {
            group_id, msg_id, ..
        }
        | InboundEvent::GroupMessageDeleted {
            group_id, msg_id, ..
        }
        | InboundEvent::GroupMessagePinned {
            group_id, msg_id, ..
        } => Some((group_id, Some(msg_id))),
        InboundEvent::GroupReaction {
            group_id,
            target_msg_id,
            ..
        } => Some((group_id, Some(target_msg_id))),
        _ => None,
    }
}

impl HeldGroupContent {
    /// What versions before [`HeldGroupChange`] read in its place: a deletion of no message.
    fn none() -> Self {
        HeldGroupContent::Delete {
            msg_id: String::new(),
        }
    }

    /// The message this is, if it is one.
    fn message(&self) -> Option<&str> {
        match self {
            HeldGroupContent::Message { msg_id, .. }
            | HeldGroupContent::Attachment { msg_id, .. } => Some(msg_id),
            _ => None,
        }
    }
}

impl HeldGroupEvent {
    /// `event` as it is kept. `None` if it is not one that waits.
    fn keep(event: &InboundEvent, sender: &str, now: u64) -> Option<Self> {
        let mut change = None;
        let (at, epoch) = match event {
            InboundEvent::GroupRenamed { at, .. }
            | InboundEvent::GroupTimerUpdate { at, .. }
            | InboundEvent::GroupAvatarUpdate { at, .. }
            | InboundEvent::GroupMessagePinned { at, .. } => (*at, None),
            InboundEvent::GroupMemberLeft { epoch, .. } => (None, *epoch),
            _ => (None, None),
        };
        let content = match event.clone() {
            InboundEvent::GroupMessage {
                msg_id,
                body,
                sent_at,
                expire_secs,
                reply,
                forwarded,
                sticker,
                ..
            } => HeldGroupContent::Message {
                msg_id,
                body,
                sent_at,
                expire_secs,
                reply,
                forwarded,
                sticker: sticker.as_ref().map(Sticker::reference),
            },
            InboundEvent::GroupAttachment {
                msg_id,
                attachment,
                sent_at,
                expire_secs,
                forwarded,
                ..
            } => HeldGroupContent::Attachment {
                msg_id,
                attachment,
                sent_at,
                expire_secs,
                forwarded,
            },
            InboundEvent::GroupReaction {
                target_msg_id,
                emoji,
                add,
                ..
            } => HeldGroupContent::Reaction {
                target_msg_id,
                emoji,
                add,
            },
            InboundEvent::GroupMessageEdited {
                msg_id, body, at, ..
            } => HeldGroupContent::Edit { msg_id, body, at },
            InboundEvent::GroupMessageDeleted { msg_id, .. } => HeldGroupContent::Delete { msg_id },
            other => {
                change = Some(match other {
                    InboundEvent::GroupRenamed { name, .. } => HeldGroupChange::Renamed { name },
                    InboundEvent::GroupMemberLeft { .. } => HeldGroupChange::Left,
                    InboundEvent::GroupTimerUpdate {
                        disappearing_secs, ..
                    } => HeldGroupChange::Timer {
                        secs: disappearing_secs,
                    },
                    InboundEvent::GroupAvatarUpdate { avatar, .. } => HeldGroupChange::Avatar {
                        avatar: sanitize_avatar(avatar),
                    },
                    InboundEvent::GroupMessagePinned { msg_id, pin, .. } => {
                        HeldGroupChange::Pinned { msg_id, pin }
                    }
                    _ => return None,
                });
                HeldGroupContent::none()
            }
        };
        Some(Self {
            sender: sender.to_string(),
            received_at: now,
            content,
            device: Some(event.sender_identity_key().to_string()),
            change,
            at,
            epoch,
            room: Default::default(),
        })
    }

    /// The event as it came, but for a sticker's picture: only which one it was is known
    /// ([`HeldGroupContent::Message::sticker`]).
    fn event(&self, group_id: &str) -> InboundEvent {
        let sender_identity_key = self.device.clone().unwrap_or_else(|| self.sender.clone());
        let group_id = group_id.to_string();
        let (at, epoch) = (self.at, self.epoch);
        if let Some(change) = self.change.clone() {
            return match change {
                HeldGroupChange::Renamed { name } => InboundEvent::GroupRenamed {
                    sender_identity_key,
                    group_id,
                    name,
                    at,
                },
                HeldGroupChange::Left => InboundEvent::GroupMemberLeft {
                    sender_identity_key,
                    group_id,
                    epoch,
                },
                HeldGroupChange::Timer { secs } => InboundEvent::GroupTimerUpdate {
                    sender_identity_key,
                    group_id,
                    disappearing_secs: secs,
                    at,
                },
                HeldGroupChange::Avatar { avatar } => InboundEvent::GroupAvatarUpdate {
                    sender_identity_key,
                    group_id,
                    avatar,
                    at,
                },
                HeldGroupChange::Pinned { msg_id, pin } => InboundEvent::GroupMessagePinned {
                    sender_identity_key,
                    group_id,
                    msg_id,
                    pin,
                    at,
                },
            };
        }
        match self.content.clone() {
            HeldGroupContent::Message {
                msg_id,
                body,
                sent_at,
                expire_secs,
                reply,
                forwarded,
                sticker: _,
            } => InboundEvent::GroupMessage {
                sender_identity_key,
                group_id,
                msg_id,
                body,
                sent_at,
                expire_secs,
                reply,
                forwarded,
                sticker: None,
                after: None,
                epoch: None,
            },
            HeldGroupContent::Attachment {
                msg_id,
                attachment,
                sent_at,
                expire_secs,
                forwarded,
            } => InboundEvent::GroupAttachment {
                sender_identity_key,
                group_id,
                msg_id,
                attachment,
                sent_at,
                expire_secs,
                forwarded,
                after: None,
                epoch: None,
            },
            HeldGroupContent::Reaction {
                target_msg_id,
                emoji,
                add,
            } => InboundEvent::GroupReaction {
                sender_identity_key,
                group_id,
                target_msg_id,
                emoji,
                add,
            },
            HeldGroupContent::Edit { msg_id, body, at } => InboundEvent::GroupMessageEdited {
                sender_identity_key,
                group_id,
                msg_id,
                body,
                at,
            },
            HeldGroupContent::Delete { msg_id } => InboundEvent::GroupMessageDeleted {
                sender_identity_key,
                group_id,
                msg_id,
            },
        }
    }

    /// How much room it takes in the history.
    fn size(&self) -> usize {
        let written = || serde_json::to_vec(self).map_or(0, |written| written.len());
        *self.room.get_or_init(written)
    }

    /// The same with the picture that is kept for it, which is a file of its own.
    fn size_with_picture(&self) -> usize {
        let sticker = matches!(
            self.content,
            HeldGroupContent::Message {
                sticker: Some(_),
                ..
            }
        );
        self.size() + if sticker { STICKER_ROOM } else { 0 }
    }

    /// The setting this changes.
    fn setting(&self) -> Option<AnySetting> {
        Some(match self.change.as_ref()? {
            HeldGroupChange::Renamed { .. } => AnySetting::Name,
            HeldGroupChange::Timer { .. } => AnySetting::Timer,
            HeldGroupChange::Avatar { .. } => AnySetting::Avatar,
            HeldGroupChange::Pinned { msg_id, .. } => AnySetting::Pin(msg_id.clone()),
            HeldGroupChange::Left => return None,
        })
    }
}

impl History {
    /// Keep `event` if it is a group's and has to wait: its device speaks for no member (yet),
    /// or it is about a message that waits. Whether it was kept.
    pub(super) fn hold_group_event(&mut self, event: &InboundEvent, now: u64) -> bool {
        let Some((group_id, target)) = group_event(event) else {
            return false;
        };
        let sender = self.group_sender(group_id, event.sender_identity_key());
        let placed = self.group_member_label(group_id, &sender).is_some();
        if placed && !target.is_some_and(|id| self.message_waits(group_id, id)) {
            return false;
        }
        let Some(kept) = HeldGroupEvent::keep(event, &sender, now) else {
            return false;
        };
        let group_id = group_id.to_string();
        self.prune_held_group_content(now);
        let nobodys = |looks: &Looks, h: &HeldGroupEvent| {
            h.device
                .as_deref()
                .is_some_and(|device| looks.found_nobodys(&group_id, device))
        };
        let held = self.held_group_content.entry(group_id.clone()).or_default();
        held.push(kept);
        let mut bytes: usize = held.iter().map(HeldGroupEvent::size).sum();
        while held.len() > MAX_HELD_GROUP_EVENTS || (bytes > MAX_HELD_GROUP_BYTES && held.len() > 1)
        {
            // What a look placed with nobody goes first, then the oldest of the device that takes
            // the most room.
            let known = held.iter().position(|h| nobodys(&self.looks, h));
            bytes -= held.remove(known.unwrap_or_else(|| biggest(held))).size();
        }
        let mut room: usize = self
            .held_group_content
            .values()
            .flatten()
            .map(HeldGroupEvent::size_with_picture)
            .sum();
        while self.held_group_content.len() > MAX_HELD_GROUP_CONTENT_GROUPS
            || (room > MAX_HELD_BYTES && self.held_group_content.len() > 1)
        {
            let stalest = self
                .held_group_content
                .iter()
                .filter(|(gid, _)| **gid != group_id)
                .min_by_key(|(_, v)| v.last().map(|h| h.received_at).unwrap_or(0))
                .map(|(k, _)| k.clone());
            let gone = stalest.and_then(|gid| self.held_group_content.remove(&gid));
            let gone = gone.iter().flatten();
            room -= gone.map(HeldGroupEvent::size_with_picture).sum::<usize>();
        }
        true
    }

    /// Does the message `msg_id` wait here, not being in the thread already?
    fn message_waits(&self, group_id: &str, msg_id: &str) -> bool {
        self.group_message(group_id, msg_id).is_none()
            && self
                .held_group_content
                .get(group_id)
                .is_some_and(|held| held.iter().any(|h| h.content.message() == Some(msg_id)))
    }

    /// Drop what has waited too long: a few minutes for a device that a complete look placed
    /// with no member, days while nobody could say (a group whose invite still waits, a relay
    /// that could not be asked).
    pub(super) fn prune_held_group_content(&mut self, now: u64) {
        if self.held_group_content.is_empty() {
            return;
        }
        let (groups, looks) = (&self.groups, &self.looks);
        self.held_group_content.retain(|gid, held| {
            let known = groups.get(gid);
            held.retain(|h| {
                let answered = match &h.device {
                    Some(device) => looks.found_nobodys(gid, device),
                    None => true, // an older entry: there is no device to look for
                };
                let ttl = if known.is_some_and(|g| g.left) || (known.is_some() && answered) {
                    HELD_GROUP_CONTENT_TTL_SECS
                } else {
                    HELD_GROUP_CONTENT_UNKNOWN_TTL_SECS
                };
                now.saturating_sub(h.received_at) <= ttl
            });
            !held.is_empty()
        });
        // What such a device sends later is worth another look.
        self.looks
            .nobodys
            .retain(|(.., at)| now.saturating_sub(*at) <= HELD_GROUP_CONTENT_TTL_SECS);
    }

    /// An epoch of `group_id` was just adopted: apply what waits from whoever it lists. `before`
    /// is who was listed until then (`None`: we did not have the group). Somebody let in now
    /// brings along the last minutes only, not what they wrote while they were out.
    pub(super) fn release_after_epoch(
        &mut self,
        group_id: &str,
        before: Option<&[GroupMember]>,
        now: u64,
    ) {
        self.looks.nobodys.retain(|(gid, ..)| gid != group_id);
        if before.is_some() {
            // The epoch says who is in the group; a departure from before it does not count. (One
            // that names its list is judged by that, once it is known whose it is.)
            if let Some(held) = self.held_group_content.get_mut(group_id) {
                held.retain(|h| h.change != Some(HeldGroupChange::Left) || h.epoch.is_some());
            }
        }
        self.release_held(group_id, before, now);
    }

    /// The next look that what waits asks for, if any: every member of the group, under the
    /// name it lists and the one they gave us since, and our own account.
    pub fn next_look(&self) -> Option<Look> {
        let asked = |gid: &String| -> Vec<String> {
            if self.groups.get(gid).is_none_or(|g| g.left) {
                return Vec::new();
            }
            let held = self.held_group_content[gid].iter();
            let devices: HashSet<&String> = held.filter_map(|h| h.device.as_ref()).collect();
            let open = |device: &&String| !self.looks.found_nobodys(gid, device);
            devices.into_iter().filter(open).cloned().collect()
        };
        // The one that has waited longest first, but one that gets no answers holds up none.
        let since = |gid: &String| self.held_group_content[gid].first().map(|h| h.received_at);
        let unanswered = |gid: &String| self.looks.unanswered.get(gid).copied().unwrap_or(0);
        let group_id = self
            .held_group_content
            .keys()
            .filter(|gid| !asked(gid).is_empty())
            .min_by_key(|gid| (unanswered(gid), since(gid), gid.to_string()))?
            .clone();
        let wait = self
            .looks
            .not_before
            .map(|at| at.saturating_duration_since(Instant::now()))
            .unwrap_or_default();
        Some(Look {
            names: self.names_to_look_at(&group_id),
            devices: asked(&group_id),
            members: self.groups[&group_id].members.clone(),
            group_id,
            wait,
        })
    }

    fn names_to_look_at(&self, group_id: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for m in self.groups.get(group_id).iter().flat_map(|g| &g.members) {
            names.push(m.username.clone());
            names.extend(self.introduced.get(&m.identity_key).cloned());
            names.extend(self.username_for_peer(&m.identity_key));
        }
        let mut seen = HashSet::new();
        names.retain(|name| seen.insert(name.clone()));
        names
    }

    /// Of whom the answers to `look` raise the question whether they handed their key on: the
    /// members, and contacts among them, whose name has another key than they are known by here.
    pub fn changed_keys(&self, look: &Look, answers: &[(String, Resolved)]) -> Vec<KeyChange> {
        let mut changed = Vec::new();
        for (name, (resolved, _)) in answers {
            let now = resolved.primary_key.as_str();
            let goes_by = |m: &&GroupMember| {
                m.username == *name || self.introduced.get(&m.identity_key) == Some(name)
            };
            let mut listed = look.members.iter().filter(goes_by);
            let listed = listed.next().map(|m| m.identity_key.as_str());
            for known in listed.into_iter().chain(self.accepted_key(name)) {
                if let Some(change) = self.key_change(name, known, now) {
                    if !changed.contains(&change) {
                        changed.push(change);
                    }
                }
            }
        }
        changed
    }

    /// Every name of `look` was answered (`answers`; a name the log does not have is left out),
    /// or not every one (`None`). Applies what the answers place with a member, and returns it
    /// for the shell to tell about.
    pub fn conclude_look(
        &mut self,
        look: &Look,
        answers: Option<&[(String, Resolved)]>,
        now: u64,
    ) -> Vec<InboundEvent> {
        let mut released = Vec::new();
        // Another list by now: these are not all of its names.
        let same = self.names_to_look_at(&look.group_id) == look.names;
        if let Some(answers) = answers.filter(|_| same) {
            for (name, (resolved, update)) in answers {
                // A contact whose key changed otherwise than by their own hand: nothing is taken
                // from it before the user accepts the change.
                let known = self.accepted_key(name);
                if known.is_some_and(|key| !self.same_account(key, &resolved.primary_key)) {
                    continue;
                }
                // (One that is refused says nothing about anybody's device.)
                let _ = self.apply_resolved(name, resolved, update);
            }
            if self.groups.get(&look.group_id).is_some_and(|g| !g.left) {
                released = self.release_held(&look.group_id, None, now);
            }
            // What is left of what it was about is nobody's.
            for device in &look.devices {
                let mut held = self.held_group_content.get(&look.group_id).into_iter();
                let waits = held.any(|held| held.iter().any(|h| h.device.as_ref() == Some(device)));
                if waits && !self.looks.found_nobodys(&look.group_id, device) {
                    let mark = (look.group_id.clone(), device.clone(), now);
                    self.looks.nobodys.push(mark);
                }
            }
        }
        let looks = &mut self.looks;
        if answers.is_some() {
            looks.unanswered.remove(&look.group_id);
        } else {
            *looks.unanswered.entry(look.group_id.clone()).or_default() += 1;
        }
        looks.pause = if released.is_empty() {
            (looks.pause * 2).clamp(FIRST_PAUSE, LONGEST_PAUSE)
        } else {
            Duration::ZERO
        };
        looks.not_before = Some(Instant::now() + looks.pause);
        released
    }

    /// The devices of `group_id`'s members were just looked up for something else: apply what waits
    /// from them, and return it for the shell to tell about.
    pub fn release_known(&mut self, group_id: &str, now: u64) -> Vec<InboundEvent> {
        match self.held_group_content.contains_key(group_id) {
            true => self.release_held(group_id, None, now),
            false => Vec::new(),
        }
    }

    /// Apply what waits in `group_id` from devices that speak for a member by now, in the
    /// order it came. (`before`: see [`release_after_epoch`](Self::release_after_epoch).)
    /// Returns what was applied.
    fn release_held(
        &mut self,
        group_id: &str,
        before: Option<&[GroupMember]>,
        now: u64,
    ) -> Vec<InboundEvent> {
        let mut released = Vec::new();
        let mut keep: Vec<HeldGroupEvent> = Vec::new();
        for h in self.held_group_content.remove(group_id).unwrap_or_default() {
            let sender = match &h.device {
                Some(device) => self.group_sender(group_id, device),
                None => h.sender.clone(),
            };
            let event = h.event(group_id);
            let target = group_event(&event).and_then(|(_, target)| target);
            let behind = target
                .is_some_and(|id| keep.iter().any(|other| other.content.message() == Some(id)));
            // One of two members' own: which of them wrote it, nobody can say.
            let contested = h.device.as_deref().is_some_and(|device| {
                let group = self.groups.get(group_id);
                group.is_some_and(|g| self.contested(g, device))
            });
            let nobodys = contested || self.group_member_label(group_id, &sender).is_none();
            if behind || nobodys {
                keep.push(h);
                continue;
            }
            let let_in = before.is_some_and(|b| b.iter().all(|m| m.identity_key != sender));
            let late = now.saturating_sub(h.received_at) > HELD_GROUP_CONTENT_TTL_SECS;
            if (let_in && late) || self.peer_blocked(&sender) {
                continue;
            }
            // One from before, of a device still nobody's, is older than this one, if it does not
            // say when it was made.
            if let Some(setting) = h.setting() {
                keep.retain(|k| k.at.is_some() || k.setting().as_ref() != Some(&setting));
            }
            // (An id that is there already is another message's: it stays what it is.)
            let sticker = match h.content {
                HeldGroupContent::Message {
                    msg_id, sticker, ..
                } if self.group_message(group_id, &msg_id).is_none() => {
                    sticker.map(|sticker| (msg_id, sticker))
                }
                _ => None,
            };
            self.apply_placed(&event, now, Some(h.received_at));
            if let Some((msg_id, sticker)) = sticker {
                self.set_group_sticker(group_id, &msg_id, sticker);
            }
            released.push(event);
        }
        if !keep.is_empty() {
            self.held_group_content.insert(group_id.to_string(), keep);
        }
        self.prune_held_group_content(now);
        released
    }

    /// A setting of `group_id` is being changed: a change to it that waits is older, and comes
    /// to nothing, unless it says when it was made.
    pub(super) fn note_setting(&mut self, group_id: &str, setting: AnySetting) {
        if let Some(held) = self.held_group_content.get_mut(group_id) {
            held.retain(|h| h.at.is_some() || h.setting().as_ref() != Some(&setting));
            if held.is_empty() {
                self.held_group_content.remove(group_id);
            }
        }
    }

    /// How many group events wait (for the diagnostic, and tests).
    pub fn held_group_events(&self, group_id: &str) -> usize {
        self.held_group_content.get(group_id).map_or(0, Vec::len)
    }
}

/// Where the oldest event is of the device whose events take the most room in `held`.
fn biggest(held: &[HeldGroupEvent]) -> usize {
    let mut room: HashMap<&Option<String>, usize> = HashMap::new();
    for h in held {
        *room.entry(&h.device).or_default() += h.size();
    }
    let most = room
        .into_iter()
        .max_by_key(|(device, bytes)| (*bytes, *device));
    let theirs = |h: &HeldGroupEvent| most.is_some_and(|(device, _)| h.device == *device);
    held.iter().position(theirs).unwrap_or(0)
}

impl Looks {
    fn found_nobodys(&self, group_id: &str, device: &str) -> bool {
        self.nobodys
            .iter()
            .any(|(gid, d, _)| gid == group_id && d == device)
    }
}
