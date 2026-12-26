//! What a group is still to be told: a message edited or deleted, a new name, who is in it, that
//! we left, a reaction.
//!
//! What the user does is done here at once, and what the others are to hear of it goes on this
//! list in the same write of the history, as it will be on the wire. Nothing is sealed or posted
//! by the command. The group's own task then takes the list up in the order it was made
//! ([`Client::tell_group`](crate::Client::tell_group)), with every device of everybody it is for
//! as the relay has them by then, and before it seals any message that was written later. So it
//! works without a network, and whenever the process ends it is known what was said and to whom.
//!
//! Each entry names whom it is for ([`PendingGroupChange::to`]): somebody who was removed has to
//! hear of that, and of a group we left nothing is here any more but what the others are to be
//! told.
//!
//! A device the relay has no keys for holds up nobody. The entry stays for it alone and is looked
//! at again when a device that is owed a message is ([`Owed`]).
//!
//! **Others did something meanwhile.** Something may be put down for a while before it is told, and
//! what waited at the relay is read first ([`History::group_waits_to_read`]). Of a setting (its
//! name, its timer, its picture, a pin) the later one stands, by the time each says it was made
//! (`settings`); from an older build, which does not say, the last one told is what everybody has:
//! ours, while it is still to be told ([`History::gives_way`]). Whoever left is told nothing more,
//! and is not brought back by a list signed before that was read ([`History::list_has_who_left`]).
//!
//! What is stored is an optional field an older build ignores: it has the change itself, in the
//! group, and does not tell the others. The payload is kept as text, not as a variant of an enum:
//! a history with a kind in it that the reading build does not know would open as an empty one.

use super::had::Had;
use super::held::AnySetting;
use super::*;
use crate::ChatPayload;

/// How many entries wait for devices without keys (oldest forgotten first), and for how long.
const WAITING_KEPT: usize = 500;
const KEEP_SECS: u64 = 30 * 24 * 3600;
/// What leaving a group sets ([`PendingGroupChange::sets`]).
const LEFT: &str = "left";
/// What changing one of the group's settings does; for a pin, [`pin_of`].
pub(super) const NAME: &str = "name";
pub(super) const TIMER: &str = "timer";
pub(super) const PICTURE: &str = "picture";
/// The group's picture beside a list that has no room for it: no change of ours.
const PICTURE_BESIDE: &str = "picture beside the list";

pub(super) fn pin_of(msg_id: &str) -> String {
    format!("pin {msg_id}")
}

/// Something done to a group here that the others in it are to hear of.
#[derive(Debug, Clone, Copy)]
pub enum GroupNews<'a> {
    /// An edit of a message of ours ([`History::new_group_edit`]), made here.
    Edited(&'a Change),
    Deleted {
        msg_id: &'a str,
    },
    Reaction {
        msg_id: &'a str,
        emoji: &'a str,
        add: bool,
    },
    Pinned {
        msg_id: &'a str,
        pin: bool,
    },
    Renamed {
        name: &'a str,
    },
    Timer {
        secs: Option<u64>,
    },
    /// The group's picture is the one stored now.
    Picture,
    /// Who is in it, signed by its admin.
    Members(&'a GroupEpoch),
    /// We are not in it any more.
    Left,
}

/// One thing a group is to be told, and who has not been yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingGroupChange {
    /// The id each copy of it has on the wire.
    pub id: String,
    pub group_id: String,
    /// The [`ChatPayload`], as JSON.
    payload: String,
    /// What it sets, if the next one that sets the same takes its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sets: Option<String>,
    /// The message it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Whom it is for, besides our own other devices.
    pub to: Vec<GroupMember>,
    /// The devices it was sealed for: mailbox and identity key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sealed_for: Vec<(String, String)>,
    /// The devices it could not be sealed for yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<(String, String)>,
    /// Everybody's devices were looked up, and it has gone to all but those `without`.
    #[serde(default)]
    pub looked: bool,
    pub since: u64,
}

impl PendingGroupChange {
    /// As it goes on the wire. `None`: a kind this build does not know.
    pub(crate) fn payload(&self) -> Option<ChatPayload> {
        serde_json::from_str(&self.payload).ok()
    }

    /// The new list of who is in the group, if this is one.
    fn list(&self) -> Option<GroupEpoch> {
        match self.payload() {
            Some(ChatPayload::GroupRoster { epoch, .. }) if self.sets.is_none() => Some(epoch),
            _ => None,
        }
    }

    /// Does it change a setting of the group's, which others may have changed too?
    fn is_setting(&self) -> bool {
        self.sets.as_deref().is_some_and(|sets| {
            [NAME, TIMER, PICTURE].contains(&sets) || sets.starts_with(&pin_of(""))
        })
    }

    #[cfg(test)]
    pub(super) fn payload_for_tests(&mut self) -> &mut String {
        &mut self.payload
    }

    /// Nobody has it, or may have it.
    fn untold(&self) -> bool {
        !self.looked && self.sealed_for.is_empty()
    }
}

impl History {
    /// Put down that everybody in `group_id` is to hear of `news`, which the caller has done here.
    /// (Of leaving: before the group is deleted.) The caller writes the history, and then has the
    /// group's task take it up. False for a group that is not here.
    pub fn tell_group(&mut self, group_id: &str, news: GroupNews, now: u64) -> bool {
        let to = self.groups.get(group_id).map(|g| g.members.clone());
        to.is_some_and(|mut to| {
            // Of a message of ours only who has it hears. (That one is deleted, also who may have
            // it: that says nothing of what was in it.)
            let of = |msg_id: Option<&str>, m: &GroupMember| {
                msg_id.map_or(Had::Yes, |id| self.had(group_id, id, &m.identity_key))
            };
            match news {
                GroupNews::Edited(edit) => {
                    to.retain(|m| of(edit.msg_id.as_deref(), m) == Had::Yes);
                }
                GroupNews::Deleted { msg_id } => to.retain(|m| of(Some(msg_id), m) != Had::No),
                _ => {}
            }
            self.tell(group_id, news, to, now)
        })
    }

    fn tell(&mut self, group_id: &str, news: GroupNews, to: Vec<GroupMember>, now: u64) -> bool {
        let id = group_id.to_string();
        let owned = str::to_string;
        // When: later than what it replaces, on every device.
        let what = match news {
            GroupNews::Renamed { .. } => Some(AnySetting::Name),
            GroupNews::Timer { .. } => Some(AnySetting::Timer),
            GroupNews::Picture => Some(AnySetting::Avatar),
            GroupNews::Pinned { msg_id, .. } => Some(AnySetting::Pin(owned(msg_id))),
            _ => None,
        };
        let at = what.and_then(|what| self.set_in_group_here(group_id, &what));
        let left_with = matches!(news, GroupNews::Left).then(|| self.we_leave(group_id));
        let Some(g) = self.groups.get(group_id) else {
            return false;
        };
        let (payload, sets, about) = match news {
            GroupNews::Edited(edit) => {
                let msg_id = edit.msg_id.as_deref().unwrap_or_default();
                (
                    ChatPayload::GroupEdit {
                        group_id: id,
                        msg_id: owned(msg_id),
                        body: edit.body.clone().unwrap_or_default(),
                        at: edit.at,
                    },
                    Some(format!("words {msg_id}")),
                    Some(msg_id),
                )
            }
            GroupNews::Deleted { msg_id } => (
                ChatPayload::GroupDeleteMsg {
                    group_id: id,
                    msg_id: owned(msg_id),
                },
                Some(format!("words {msg_id}")),
                Some(msg_id),
            ),
            GroupNews::Reaction { msg_id, emoji, add } => (
                ChatPayload::GroupReaction {
                    group_id: id,
                    target_msg_id: owned(msg_id),
                    emoji: owned(emoji),
                    add,
                    ts: now,
                },
                Some(format!("reaction {msg_id} {emoji}")),
                Some(msg_id),
            ),
            GroupNews::Pinned { msg_id, pin } => (
                ChatPayload::GroupPinMsg {
                    group_id: id,
                    msg_id: owned(msg_id),
                    pin,
                    at,
                },
                Some(pin_of(msg_id)),
                Some(msg_id),
            ),
            GroupNews::Renamed { name } => (
                ChatPayload::GroupRename {
                    group_id: id,
                    name: owned(name),
                    at,
                },
                Some(owned(NAME)),
                None,
            ),
            GroupNews::Timer { secs } => (
                ChatPayload::GroupTimer {
                    group_id: id,
                    secs,
                    at,
                },
                Some(owned(TIMER)),
                None,
            ),
            GroupNews::Picture => (
                ChatPayload::GroupAvatar {
                    group_id: id,
                    avatar: g.avatar.clone(),
                    at,
                },
                Some(owned(PICTURE)),
                None,
            ),
            // (Each is needed: one that hands the admin's part on can only be followed by the next.)
            GroupNews::Members(epoch) => (
                ChatPayload::GroupRoster {
                    epoch: epoch.clone(),
                    name: g.name.clone(),
                    disappearing_secs: Some(g.disappearing_secs.unwrap_or(0)),
                    avatar: g.avatar.clone(),
                    beside: Some(g.beside(epoch)),
                },
                None,
                None,
            ),
            GroupNews::Left => (
                ChatPayload::GroupLeave {
                    group_id: id,
                    epoch: left_with.flatten(),
                },
                Some(owned(LEFT)),
                None,
            ),
        };
        let deleted = matches!(news, GroupNews::Deleted { .. });
        self.group_changes.retain(|c| {
            let same = c.sets.is_some() && c.sets == sets;
            let of_it = deleted && c.about.is_some() && c.about.as_deref() == about;
            c.group_id != group_id || !(same || of_it)
        });
        let about = about.map(str::to_string);
        let id = crate::random_msg_id();
        self.put_down(group_id, id, &payload, sets, about, to, now);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn put_down(
        &mut self,
        group_id: &str,
        id: String,
        payload: &ChatPayload,
        sets: Option<String>,
        about: Option<String>,
        to: Vec<GroupMember>,
        now: u64,
    ) {
        self.group_changes.push(PendingGroupChange {
            id,
            group_id: group_id.to_string(),
            payload: serde_json::to_string(payload).expect("a payload serializes"),
            sets,
            about,
            to,
            sealed_for: Vec::new(),
            without: Vec::new(),
            looked: false,
            since: now,
        });
    }

    /// A message of ours to `group_id`, as it goes out behind what the group is told, by itself:
    /// the group is about to go from here.
    pub(crate) fn tell_message(
        &mut self,
        group_id: &str,
        m: &Unsent,
        said: &ChatPayload,
        now: u64,
    ) {
        if let Some(g) = self.groups.get(group_id) {
            let mut to = g.members.clone();
            to.retain(|member| !m.not_for.contains(&member.identity_key));
            self.put_down(group_id, m.msg_id.clone(), said, None, None, to, now);
        }
    }

    /// The group `convo` is about to go from here, and what was written to it is still to go out:
    /// what is sealed goes as it is, our own devices' copies with the members'. What was only
    /// typed is returned, in order. (What failed is not sent by leaving.)
    pub(crate) fn let_go_unsent(&mut self, convo: &str) -> Vec<Unsent> {
        let (its, kept) = std::mem::take(&mut self.unsent)
            .into_iter()
            .partition(|m| m.convo == convo);
        self.unsent = kept;
        for i in &mut self.outbox {
            if its.iter().any(|m: &Unsent| m.is_ours(&i.envelope)) {
                i.due_at = 0;
            }
        }
        let typed = |m: &Unsent| m.sealed.is_none() && m.failed.is_none();
        its.into_iter().filter(typed).collect()
    }

    /// Adopt `epoch`, signed here (or by another device of ours), and put it down for everybody
    /// who was in the group and everybody who is by it.
    pub fn hand_on_epoch(&mut self, epoch: &GroupEpoch, now: u64) -> Result<(), GroupEpochError> {
        self.hand_on(epoch, None, now)
    }

    /// The same for the first epoch of a group made here, called `name`.
    pub fn start_group(
        &mut self,
        epoch: &GroupEpoch,
        name: &str,
        now: u64,
    ) -> Result<(), GroupEpochError> {
        self.hand_on(epoch, Some(name), now)
    }

    fn hand_on(
        &mut self,
        epoch: &GroupEpoch,
        name: Option<&str>,
        now: u64,
    ) -> Result<(), GroupEpochError> {
        let before = self.groups.get(&epoch.group_id);
        let before = before.map(|g| g.members.clone()).unwrap_or_default();
        let beside = self.beside_of(epoch);
        if let GroupEpochOutcome::Refused(why) = self.adopt_epoch(epoch, None, Some(&beside)) {
            return Err(why);
        }
        if let Some(name) = name {
            self.set_group_name(&epoch.group_id, name);
        }
        self.say_who_came_and_went(epoch, &before, true, now);
        let mut to = members_from_epoch(epoch);
        let gone = |m: &GroupMember| !epoch.is_member(&m.identity_key);
        to.extend(before.into_iter().filter(gone));
        self.tell(&epoch.group_id, GroupNews::Members(epoch), to, now);
        Ok(())
    }

    /// The lists of `group_id` that are about to be sealed: somebody they let in gets the group's
    /// name, timer and picture as they are now, not as they were when the list was put down. (Of a
    /// group that is gone from here: as they were.)
    ///
    /// A long list and a large picture do not fit into one envelope: the picture goes after it.
    pub(crate) fn lists_as_of_now(&mut self, group_id: &str, now: u64) {
        let group = self.groups.get(group_id);
        let mut apart = None;
        for c in self.group_changes.iter_mut() {
            let beside = c.sets.as_deref() == Some(PICTURE_BESIDE);
            if c.group_id != group_id || (c.sets.is_some() && !beside) {
                continue;
            }
            let mut payload = c.payload();
            match (&mut payload, group) {
                (Some(ChatPayload::GroupAvatar { avatar, at, .. }), Some(g)) => {
                    *avatar = g.avatar.clone();
                    *at = g.set.picture.as_ref().map(|set| set.at);
                }
                (
                    Some(ChatPayload::GroupRoster {
                        name,
                        disappearing_secs,
                        avatar,
                        beside,
                        ..
                    }),
                    Some(g),
                ) => {
                    if let Some(beside) = beside {
                        beside.set = g.set.for_list();
                    }
                    *name = g.name.clone();
                    *disappearing_secs = Some(g.disappearing_secs.unwrap_or(0));
                    *avatar = g.avatar.clone();
                }
                (Some(ChatPayload::GroupRoster { .. }), None) => {}
                _ => continue,
            }
            c.payload = serde_json::to_string(&payload).expect("a payload serializes");
            let Some(ChatPayload::GroupRoster {
                epoch,
                avatar,
                beside,
                ..
            }) = &mut payload
            else {
                continue;
            };
            if c.payload.len() > crate::textlimit::MAX_TEXT && avatar.is_some() {
                let picture = avatar.take();
                let set = beside.as_mut().and_then(|b| b.set.picture.take());
                let mut to = c.to.clone();
                to.retain(|m| epoch.is_member(&m.identity_key));
                c.payload = serde_json::to_string(&payload).expect("a payload serializes");
                // (Once: whoever has the list already has the picture, or it waits for them.)
                if c.untold() {
                    apart = Some((c.id.clone(), picture, set.map(|set| set.at), to));
                }
            }
        }
        let Some((list, avatar, at, to)) = apart else {
            return;
        };
        self.group_changes
            .retain(|c| c.group_id != group_id || c.sets.as_deref() != Some(PICTURE_BESIDE));
        let picture = ChatPayload::GroupAvatar {
            group_id: group_id.to_string(),
            avatar,
            at,
        };
        let (id, sets) = (crate::random_msg_id(), Some(PICTURE_BESIDE.to_string()));
        self.put_down(group_id, id, &picture, sets, None, to, now);
        let picture = self.group_changes.pop().expect("it was put down");
        let list = self.group_changes.iter().position(|c| c.id == list);
        let behind = list.map_or(self.group_changes.len(), |at| at + 1);
        self.group_changes.insert(behind, picture);
    }

    /// Is something put down for `group_id` that must not be told before everything is read that
    /// waited at the relay? Its settings and the list of who is in it: others may have changed the
    /// one meanwhile, and left the other.
    pub fn group_waits_to_read(&self, group_id: &str) -> bool {
        let its = self.group_changes.iter();
        let mut its = its.filter(|c| c.group_id == group_id && !c.looked);
        its.any(|c| c.is_setting() || c.list().is_some())
    }

    /// Somebody else, or another device of ours, changed what `sets` names in `group_id`, and one of
    /// the two changes does not say when it was made (else: `takes_setting`). The last
    /// one told is what everybody has. False if that will be ours: nobody has heard of it yet, and
    /// it goes to all of them behind this one. Else it is theirs, and whoever still waits for ours
    /// does not get it any more.
    pub(super) fn gives_way(&mut self, group_id: &str, sets: &str) -> bool {
        let same =
            |c: &PendingGroupChange| c.group_id == group_id && c.sets.as_deref() == Some(sets);
        if self.group_changes.iter().any(|c| same(c) && c.untold()) {
            return false;
        }
        self.group_changes.retain(|c| !same(c));
        true
    }

    /// A later change of what `sets` names in `group_id` is known: whoever still waits for ours does
    /// not get it.
    pub(super) fn withdraw_setting(&mut self, group_id: &str, sets: &str) {
        self.group_changes
            .retain(|c| c.group_id != group_id || c.sets.as_deref() != Some(sets));
    }

    /// `newcomers` are to hear of `what` in `group_id` too, as it is here and was set here.
    pub(super) fn tell_too(
        &mut self,
        group_id: &str,
        what: &AnySetting,
        newcomers: &[GroupMember],
        now: u64,
    ) {
        let Some(g) = self.groups.get(group_id) else {
            return;
        };
        let sets = what.sets();
        let its = |c: &&mut PendingGroupChange| {
            c.group_id == group_id && c.sets.as_deref() == Some(sets.as_str()) && !c.looked
        };
        if let Some(c) = self.group_changes.iter_mut().find(its) {
            let new = newcomers.iter().filter(|n| !c.to.contains(n));
            let new: Vec<GroupMember> = new.cloned().collect();
            c.to.extend(new);
            return;
        }
        let id = group_id.to_string();
        let at = |set: &Option<EditedAt>| set.as_ref().map(|set| set.at);
        let payload = match what {
            AnySetting::Name => ChatPayload::GroupRename {
                group_id: id,
                name: g.name.clone(),
                at: at(&g.set.name),
            },
            AnySetting::Timer => ChatPayload::GroupTimer {
                group_id: id,
                secs: g.disappearing_secs,
                at: at(&g.set.timer),
            },
            AnySetting::Avatar => ChatPayload::GroupAvatar {
                group_id: id,
                avatar: g.avatar.clone(),
                at: at(&g.set.picture),
            },
            AnySetting::Pin(_) => return, // of a message they do not have
        };
        let id = crate::random_msg_id();
        self.put_down(
            group_id,
            id,
            &payload,
            Some(sets),
            None,
            newcomers.to_vec(),
            now,
        );
        self.news_for.push(group_id.to_string());
    }

    /// The groups for which something was put down as what came in was applied, since this was last
    /// asked: their tasks are to look.
    pub fn groups_with_news(&mut self) -> Vec<String> {
        std::mem::take(&mut self.news_for)
    }

    /// That we leave `group_id`, which nobody was told yet, is said to be with the list `epoch`.
    pub(super) fn leave_with(&mut self, group_id: &str, epoch: u64) {
        for c in &mut self.group_changes {
            if c.group_id != group_id || c.sets.as_deref() != Some(LEFT) || !c.untold() {
                continue;
            }
            let payload = ChatPayload::GroupLeave {
                group_id: group_id.to_string(),
                epoch: Some(epoch),
            };
            c.payload = serde_json::to_string(&payload).expect("a payload serializes");
        }
    }

    /// We left `group_id`, a list signed here before that is still to be told, and somebody on it
    /// has left since (they are told nothing more: [`tell_no_more`](Self::tell_no_more)). The group
    /// is gone from here, and one more list can be signed all the same, from that one: the admin's
    /// part it is signed with, and who is on it.
    pub fn list_to_follow(&self, group_id: &str) -> Option<(GroupAdmin, Vec<GroupMember>)> {
        if self.groups.contains_key(group_id) {
            return None;
        }
        let (at, last) = self.last_list(group_id)?;
        let to = &self.group_changes[at].to;
        let stays = |m: &&GroupMember| {
            to.iter().any(|t| t.identity_key == m.identity_key) || self.has_our_key(m)
        };
        let listed = members_from_epoch(&last);
        let members: Vec<GroupMember> = listed.iter().filter(stays).cloned().collect();
        let admin = GroupAdmin {
            epoch_seq: last.seq,
            admin_key: last.admin_key,
            admin_identity_key: last.admin_identity_key,
            creator_admin_key: None,
        };
        (members.len() < listed.len()).then_some((admin, members))
    }

    /// The last list still to be told to `group_id`, and where it is.
    fn last_list(&self, group_id: &str) -> Option<(usize, GroupEpoch)> {
        let its = self.group_changes.iter().enumerate().rev();
        let mut its = its.filter(|(_, c)| c.group_id == group_id && !c.looked);
        its.find_map(|(at, c)| Some((at, c.list()?)))
    }

    /// `epoch` was signed for that ([`list_to_follow`](Self::list_to_follow)): it goes right behind
    /// the one it follows, and we leave with it.
    pub fn follow_list(&mut self, epoch: &GroupEpoch, now: u64) -> bool {
        let group_id = epoch.group_id.as_str();
        let Some((at, last)) = self.last_list(group_id) else {
            return false;
        };
        let before = &self.group_changes[at];
        let mut payload = before.payload();
        let Some(ChatPayload::GroupRoster {
            epoch: listed,
            beside,
            ..
        }) = &mut payload
        else {
            return false;
        };
        if let Some(beside) = beside {
            let since = last.members.iter().zip(&beside.since);
            let stays = since.filter(|(m, _)| epoch.is_member(&m.identity_key));
            beside.since = stays.map(|(_, since)| *since).collect();
        }
        *listed = epoch.clone();
        let mut to = before.to.clone();
        to.retain(|m| epoch.is_member(&m.identity_key));
        let payload = payload.expect("looked at above");
        let id = crate::random_msg_id();
        self.put_down(group_id, id, &payload, None, None, to, now);
        let list = self.group_changes.pop().expect("it was put down");
        self.group_changes.insert(at + 1, list);
        self.leave_with(group_id, epoch.seq);
        true
    }

    /// The holder of `device` said that they left `group_id`: nothing it is still to be told is for
    /// them. (Also somebody we took off it meanwhile, who does not have the group any more.)
    pub(super) fn tell_no_more(&mut self, group_id: &str, device: &str) {
        let listed = self.group_sender(group_id, device);
        let account = self.attribute_device(device);
        let theirs = |m: &GroupMember| {
            let key = m.identity_key.as_str();
            key == listed || self.same_account(key, &account) || self.same_account(key, &listed)
        };
        let to = self.group_changes.iter().filter(|c| c.group_id == group_id);
        let gone = to.flat_map(|c| &c.to).filter(|m| theirs(m));
        let gone: HashSet<String> = gone.map(|m| m.identity_key.clone()).collect();
        if gone.is_empty() {
            return;
        }
        for c in &mut self.group_changes {
            if c.group_id == group_id {
                c.to.retain(|m| !gone.contains(&m.identity_key));
            }
        }
    }

    /// Does the last list of `group_id` that is still to be told have somebody in it who is not in
    /// the group any more? Whoever takes it over takes them back in, unless another list follows.
    pub fn list_has_who_left(&self, group_id: &str) -> bool {
        let Some(group) = self.groups.get(group_id).filter(|g| !g.left) else {
            return false;
        };
        let its = self.group_changes.iter().rev();
        let mut its = its.filter(|c| c.group_id == group_id && !c.looked);
        let Some(list) = its.find_map(PendingGroupChange::list) else {
            return false;
        };
        let there = |key: &str| group.members.iter().any(|m| m.identity_key == key);
        let gone = |key: &str| !there(key) && !self.is_ours(key);
        list.members.iter().any(|m| gone(&m.identity_key))
    }

    /// We left `group_id` on another device of ours, and everybody was told by that one. If a list
    /// signed here is still to be told, it has us in it: they hear once more that we left, after it.
    pub(super) fn leave_behind_the_list(&mut self, group_id: &str, now: u64) {
        let its = self.group_changes.iter();
        let mut its = its.filter(|c| c.group_id == group_id && !c.looked);
        if its.any(|c| c.list().is_some()) {
            self.tell_group(group_id, GroupNews::Left, now);
        }
    }

    /// Whom what is put down for `group_id` is for: all of it with `all`, else what is new. `None`
    /// if there is nothing.
    pub fn group_changes_for(&self, group_id: &str, all: bool) -> Option<Vec<Listed>> {
        let its = self.group_changes.iter().rev();
        let mut its = its
            .filter(|c| c.group_id == group_id && (all || !c.looked))
            .peekable();
        its.peek()?;
        // (Each once, under the name they were listed by last.)
        let mut to: Vec<&GroupMember> = Vec::new();
        for m in its.flat_map(|c| &c.to) {
            let there = to.iter().any(|t| t.identity_key == m.identity_key);
            if !there && !self.has_our_key(m) {
                to.push(m);
            }
        }
        Some(to.into_iter().map(|m| self.listed_now(m)).collect())
    }

    /// What `group_id` is still to be told, oldest first.
    pub fn group_changes_in(&self, group_id: &str) -> Vec<PendingGroupChange> {
        let its = self.group_changes.iter();
        its.filter(|c| c.group_id == group_id).cloned().collect()
    }

    /// The devices (their keys) that something put down for `group_id` waits for.
    pub fn group_changes_need<'a>(&'a self, group_id: &'a str) -> impl Iterator<Item = &'a str> {
        let its = self.group_changes.iter();
        let its = its.filter(move |c| c.looked && c.group_id == group_id);
        its.flat_map(|c| c.without.iter().map(|(_, key)| key.as_str()))
    }

    /// Is there something new to tell `group_id`?
    pub fn group_has_news(&self, group_id: &str) -> bool {
        let mut its = self.group_changes.iter();
        its.any(|c| c.group_id == group_id && !c.looked)
    }

    /// The groups with something new to tell.
    pub fn groups_to_tell(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in self.group_changes.iter().filter(|c| !c.looked) {
            if !out.contains(&c.group_id) {
                out.push(c.group_id.clone());
            }
        }
        out
    }

    /// The groups in which something waits only for devices without keys, with the keys those
    /// will have. What is long past is forgotten.
    pub fn group_changes_wait_for(&mut self, now: u64) -> Vec<(String, Vec<String>)> {
        self.group_changes
            .retain(|c| !c.looked || now.saturating_sub(c.since) < KEEP_SECS);
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for c in self.group_changes.iter().filter(|c| c.looked) {
            let keys = c.without.iter().map(|(_, key)| key.clone());
            match out.iter_mut().find(|(group, _)| *group == c.group_id) {
                Some((_, all)) => all.extend(keys),
                None => out.push((c.group_id.clone(), keys.collect())),
            }
        }
        out
    }

    /// The groups in which something waits for `device` (its key, or its mailbox).
    pub fn group_changes_wait_at(&self, device: &str) -> Vec<String> {
        let is = |(mailbox, key): &(String, String)| mailbox == device || key == device;
        let its = self.group_changes.iter();
        let its = its.filter(|c| c.looked && c.without.iter().any(is));
        let mut out: Vec<String> = its.map(|c| c.group_id.clone()).collect();
        out.dedup();
        out
    }

    /// The change `id` was sealed for these devices too, and could not be for those `without`.
    /// With `looked`, that is everybody: what is left is for the members `to`, whose devices those
    /// are, or it is done.
    pub(crate) fn group_change_told(
        &mut self,
        id: &str,
        sealed_for: Vec<(String, String)>,
        without: Vec<(String, String)>,
        looked: bool,
        to: Vec<GroupMember>,
    ) {
        if looked && without.is_empty() {
            return self.group_change_done(id);
        }
        if let Some(c) = self.group_changes.iter_mut().find(|c| c.id == id) {
            if looked {
                (c.looked, c.to, c.without) = (true, to, without);
            } else {
                // (It waits for those it waited for, but for whoever has it now.)
                c.without.retain(|to| !sealed_for.contains(to));
            }
            c.sealed_for.extend(sealed_for);
        }
        // Who is in the group is forgotten last.
        while self.group_changes.iter().filter(|c| c.looked).count() > WAITING_KEPT {
            let waits = |c: &PendingGroupChange| c.looked;
            let all = &self.group_changes;
            let lesser = all.iter().position(|c| waits(c) && c.list().is_none());
            let oldest = lesser.or_else(|| all.iter().position(waits));
            self.group_changes.remove(oldest.expect("there are some"));
        }
    }

    /// The change `id` has gone to everybody it can go to.
    pub(crate) fn group_change_done(&mut self, id: &str) {
        self.group_changes.retain(|c| c.id != id);
    }

    /// Nobody has our message `msg_id` any more: there is nothing to say of it.
    pub(super) fn withdraw_group_changes_of(&mut self, msg_id: &str) {
        self.group_changes
            .retain(|c| c.about.as_deref() != Some(msg_id));
    }

    /// We left `group_id`, and the others have not been told yet: they still count us in.
    pub(super) fn leaves(&self, group_id: &str) -> bool {
        let left = |c: &PendingGroupChange| c.sets.as_deref() == Some(LEFT) && !c.looked;
        let mut its = self.group_changes.iter();
        its.any(|c| c.group_id == group_id && left(c))
    }

    /// Is the device `key` owed a message of `convo` that is out (and so in its thread)? What is
    /// said of the messages there goes behind that.
    pub(crate) fn owed_first(&self, convo: &str, key: &str) -> bool {
        let its = self.owed.iter();
        let mut its = its.filter(|o| o.key == key && o.convo == convo);
        its.any(|o| self.unsent_by_id(&o.msg_id).is_none())
    }

    /// Since when something said to `group_id` has been waiting for one of the devices `keys`.
    pub(crate) fn group_waits_since(&self, group_id: &str, keys: &[&str]) -> Option<u64> {
        let owed = self.owed.iter().filter(|o| o.convo == group_id);
        let owed = owed.filter(|o| keys.contains(&o.key.as_str()));
        let changes = self.group_changes.iter();
        let changes = changes.filter(|c| c.looked && c.group_id == group_id);
        let changes = changes.filter(|c| c.without.iter().any(|(_, k)| keys.contains(&&**k)));
        owed.map(|o| o.since).chain(changes.map(|c| c.since)).min()
    }

    /// When next something said to a group will have been waiting `long` for some device: from
    /// the first thing each waits for.
    pub fn group_waits_until(&self, now: u64, long: u64) -> Option<u64> {
        let owed = self.owed.iter().filter(|o| o.group);
        let mut waits: Vec<(&str, u64)> = owed.map(|o| (o.key.as_str(), o.since)).collect();
        for c in self.group_changes.iter().filter(|c| c.looked) {
            waits.extend(c.without.iter().map(|(_, key)| (key.as_str(), c.since)));
        }
        waits.sort_unstable();
        waits.dedup_by_key(|(key, _)| *key);
        let ends = waits.into_iter().map(|(_, since)| since + long);
        ends.filter(|at| *at > now).min()
    }
}

#[cfg(test)]
#[path = "meanwhile_tests.rs"]
mod meanwhile_tests;
#[cfg(test)]
#[path = "group_changes_tests.rs"]
mod tests;
