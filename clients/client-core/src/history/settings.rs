//! Which of two changes of one setting of a group counts: its name, its timer, its picture, the
//! pin of one of its messages.
//!
//! Any member may change them, and two may at the same moment, or without a network and told hours
//! later. The two changes reach every device in whatever order the network has them. So a change
//! says when it was made ([`EditedAt`], as an edit of a message does), every device keeps that
//! beside the setting ([`SetTimes`]), and the later one stands everywhere: whoever told first, on
//! the device it was made on as on all others. The rest is as with edits: a change made with
//! another in view is the later of the two, whatever the clocks say; clocks decide only between
//! two that did not know of each other, and the device's key if those agree.
//!
//! * A change without a time (v0.1.75 and before) counts as it did: it replaces what is there,
//!   unless one made here is still to be told ([`History::gives_way`]).
//! * A list of the group's members has the settings along for whoever it lets in, with their times
//!   ([`Beside`]). It never puts an older one in the place of a newer.
//! * Somebody who was let in while a setting was changed elsewhere is told by the device it was
//!   changed on, which hears of them by that list ([`History::tell_newcomers`]).
//! * A pin may arrive before its message: it waits for it.
//!
//! A time far in the future would leave no later one to choose. From [`LATEST`] on a time counts as
//! none, on every device alike.

use std::collections::BTreeMap;

use super::held::AnySetting;
use super::*;

/// No change is later than this (milliseconds since 1970: some 140,000 years on).
const LATEST: u64 = 1 << 52;
/// How many pins wait for their message, in one group.
const PINS_EARLY: usize = 64;

/// When the settings of a group were last changed, as far as whoever changed them said so.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTimes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<EditedAt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<EditedAt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<EditedAt>,
    /// By the message's id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pins: BTreeMap<String, PinSet>,
}

/// A message was pinned, or unpinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PinSet {
    set: EditedAt,
    pin: bool,
}

impl SetTimes {
    pub(super) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// As they go with a list of the members.
    pub(super) fn for_list(&self) -> Self {
        Self {
            pins: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// As they came with a list: without the times that count as none.
    fn heard(&self) -> Self {
        let counts = |set: &Option<EditedAt>| set.clone().filter(|set| set.at <= LATEST);
        Self {
            name: counts(&self.name),
            timer: counts(&self.timer),
            picture: counts(&self.picture),
            pins: BTreeMap::new(),
        }
    }

    fn of(&self, what: &AnySetting) -> Option<&EditedAt> {
        match what {
            AnySetting::Name => self.name.as_ref(),
            AnySetting::Timer => self.timer.as_ref(),
            AnySetting::Avatar => self.picture.as_ref(),
            AnySetting::Pin(id) => self.pins.get(id).map(|p| &p.set),
        }
    }

    /// (A pin's is noted with what it says: [`History::note_pin`].)
    fn note(&mut self, what: &AnySetting, set: EditedAt) {
        match what {
            AnySetting::Name => self.name = Some(set),
            AnySetting::Timer => self.timer = Some(set),
            AnySetting::Avatar => self.picture = Some(set),
            AnySetting::Pin(id) => {
                if let Some(p) = self.pins.get_mut(id) {
                    p.set = set;
                }
            }
        }
    }
}

impl AnySetting {
    /// What a change of it still to be told is filed under ([`PendingGroupChange::sets`]).
    pub(super) fn sets(&self) -> String {
        match self {
            AnySetting::Name => group_changes::NAME.to_string(),
            AnySetting::Timer => group_changes::TIMER.to_string(),
            AnySetting::Avatar => group_changes::PICTURE.to_string(),
            AnySetting::Pin(id) => group_changes::pin_of(id),
        }
    }
}

impl EditedAt {
    /// `at` as a change of a group's setting that came from the device `by` says it, if it does.
    pub(super) fn set(at: Option<u64>, by: &str) -> Option<Self> {
        Self::said(at.filter(|at| *at <= LATEST), by)
    }
}

impl GroupRecord {
    fn has_message(&self, id: &str) -> bool {
        self.messages.iter().any(|m| m.msg_id == id)
    }

    /// The change of `what` that `device` says it made at `at` is the one that stands here.
    pub fn stands(&self, what: GroupSetting, at: u64, device: &str) -> bool {
        let set = self.set.of(&what.into());
        set.is_some_and(|set| set.at == at && set.by == device)
    }
}

/// The settings that stand in a group's thread as they change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupSetting {
    Name,
    Timer,
}

impl From<GroupSetting> for AnySetting {
    fn from(what: GroupSetting) -> Self {
        match what {
            GroupSetting::Name => AnySetting::Name,
            GroupSetting::Timer => AnySetting::Timer,
        }
    }
}

impl History {
    /// This device's identity key, as far as it was said since the vault was opened.
    fn this_device_key(&self) -> &str {
        let key = self.this_device.as_deref();
        key.or(self.self_primary_key()).unwrap_or_default()
    }

    /// `what` in `group_id` was changed here now. What the others are told of when.
    pub(super) fn set_in_group_here(&mut self, group_id: &str, what: &AnySetting) -> Option<u64> {
        let by = self.this_device_key().to_string();
        let g = self.groups.get_mut(group_id)?;
        if let AnySetting::Pin(id) = what {
            let pin = g.messages.iter().any(|m| m.msg_id == *id && m.pinned);
            let last = g.set.of(what).cloned();
            let set = last.unwrap_or(EditedAt {
                at: 0,
                by: String::new(),
            });
            g.set.pins.insert(id.clone(), PinSet { set, pin });
        }
        let last = g.set.of(what).map_or(0, |set| set.at);
        let at = edits::unix_now_ms().max(last.saturating_add(1));
        let set = EditedAt::set(Some(at), &by)?;
        g.set.note(what, set);
        Some(at)
    }

    /// Somebody else, or another device of ours, changed `what` in `group_id`, and said when if
    /// `said` has it. Does that change stand? Then whoever still waits for one made here does not
    /// get it any more.
    pub(super) fn takes_setting(
        &mut self,
        group_id: &str,
        what: &AnySetting,
        said: Option<EditedAt>,
    ) -> bool {
        let here = self.groups.get(group_id).and_then(|g| g.set.of(what));
        let takes = match (&said, here) {
            (Some(said), Some(here)) if said <= here => false,
            (Some(_), Some(_)) => {
                self.withdraw_setting(group_id, &what.sets());
                true
            }
            // One of the two does not say when.
            _ => self.gives_way(group_id, &what.sets()),
        };
        if let (true, Some(said), Some(g)) = (takes, said, self.groups.get_mut(group_id)) {
            g.set.note(what, said);
        }
        takes
    }

    /// A message of `group_id` was pinned, or unpinned, elsewhere. If it is not here (yet), that
    /// waits for it.
    pub(super) fn pin_told(
        &mut self,
        group_id: &str,
        msg_id: &str,
        pin: bool,
        said: Option<EditedAt>,
    ) {
        let what = AnySetting::Pin(msg_id.to_string());
        if msg_id.len() > changes::MAX_ID || !self.takes_setting(group_id, &what, said.clone()) {
            return;
        }
        self.set_group_msg_pinned(group_id, msg_id, pin);
        let Some(g) = self.groups.get_mut(group_id) else {
            return;
        };
        match (said, g.set.pins.get_mut(msg_id)) {
            (Some(set), _) => {
                g.set.pins.insert(msg_id.to_string(), PinSet { set, pin });
            }
            (None, Some(p)) => p.pin = pin,
            (None, None) => return,
        }
        // Those of messages that are gone, or never came: the latest are kept.
        let early = |g: &GroupRecord| -> Vec<(EditedAt, String)> {
            let pins = g.set.pins.iter().filter(|(id, _)| !g.has_message(id));
            pins.map(|(id, p)| (p.set.clone(), id.clone())).collect()
        };
        if g.set.pins.len() > PINS_EARLY {
            let mut early = early(g);
            early.sort();
            for (_, id) in &early[..early.len().saturating_sub(PINS_EARLY)] {
                g.set.pins.remove(id);
            }
        }
    }

    /// The message `msg_id` was recorded in `group_id`: it may have been pinned before it came.
    pub(super) fn pin_early(&mut self, group_id: &str, msg_id: &str) {
        let Some(g) = self.groups.get_mut(group_id) else {
            return;
        };
        let Some(p) = g.set.pins.get(msg_id) else {
            return; // as nearly always
        };
        if let Some(m) = g.messages.iter_mut().find(|m| m.msg_id == msg_id) {
            m.pinned = p.pin;
        }
    }

    /// `list` of `group_id` says what the group's settings are, and since when if `beside` does.
    /// `back`: it lets us in, so nobody told us of what was changed since we were in it. Takes over
    /// what is newer than what is here.
    pub(super) fn settings_of_list(&mut self, group_id: &str, meta: &GroupMeta, back: bool) {
        let Some(g) = self.groups.get_mut(group_id) else {
            return;
        };
        let Some(said) = meta.beside.map(|b| b.set.heard()) else {
            if back {
                // (No picture: it was removed, or comes right behind.)
                g.avatar = None;
                self.set_group_meta(group_id, meta);
            }
            return;
        };
        let newer = |said: &Option<EditedAt>, here: &Option<EditedAt>| match back {
            true => said >= here,
            false => said > here,
        };
        let (name, timer, picture) = (
            newer(&said.name, &g.set.name) && !meta.name.trim().is_empty(),
            newer(&said.timer, &g.set.timer) && meta.disappearing_secs.is_some(),
            newer(&said.picture, &g.set.picture),
        );
        if name {
            g.name = meta.name.to_string();
            g.set.name = said.name.clone();
        }
        if timer {
            g.disappearing_secs = meta.disappearing_secs.filter(|secs| *secs > 0);
            g.set.timer = said.timer.clone();
        }
        if picture {
            g.avatar = sanitize_avatar(meta.avatar.clone());
            g.set.picture = said.picture.clone();
        }
        for (taken, what) in [
            (name, AnySetting::Name),
            (timer, AnySetting::Timer),
            (picture, AnySetting::Avatar),
        ] {
            if taken {
                self.withdraw_setting(group_id, &what.sets());
            }
        }
    }

    /// `epoch`, just adopted, lets somebody in who was not in the group `before`. Whoever signed it
    /// may not have heard yet of a setting changed on this device: nobody else tells them of it.
    pub(super) fn tell_newcomers(
        &mut self,
        epoch: &GroupEpoch,
        before: &[GroupMember],
        meta: &GroupMeta,
        now: u64,
    ) {
        let group_id = epoch.group_id.as_str();
        // (On the list, but not in the group: who left it while the list was on its way.)
        let is_in = |key: &str| {
            let mut now = self
                .groups
                .get(group_id)
                .into_iter()
                .flat_map(|g| &g.members);
            now.any(|m| m.identity_key == key)
        };
        let new = |m: &&kt_log::GroupMemberEntry| {
            !self.is_ours(&m.identity_key)
                && is_in(&m.identity_key)
                && !before.iter().any(|b| self.same_person(b, m))
        };
        let newcomers: Vec<GroupMember> = epoch
            .members
            .iter()
            .filter(new)
            .map(|m| GroupMember {
                username: m.username.clone(),
                identity_key: m.identity_key.clone(),
            })
            .collect();
        let me = self.this_device_key();
        let Some(g) = self.groups.get(group_id).filter(|_| !newcomers.is_empty()) else {
            return;
        };
        let theirs = |what: &AnySetting| meta.beside.and_then(|b| b.set.of(what));
        let picture = || sanitize_avatar(meta.avatar.clone());
        let timer = meta.disappearing_secs.filter(|secs| *secs > 0);
        let as_here = |what: &AnySetting| match what {
            _ if meta.beside.is_some() => false,
            // (A list that does not say when they were set.)
            AnySetting::Name => g.name == meta.name,
            AnySetting::Timer => g.disappearing_secs == timer,
            _ => g.avatar == picture(),
        };
        let mine = |what: &AnySetting| {
            let here = g.set.of(what);
            here.is_some_and(|here| here.by == me) && here > theirs(what) && !as_here(what)
        };
        let settings = [AnySetting::Name, AnySetting::Timer, AnySetting::Avatar];
        let mine: Vec<AnySetting> = settings.into_iter().filter(|w| mine(w)).collect();
        for what in mine {
            self.tell_too(group_id, &what, &newcomers, now);
        }
    }

    /// Another history of ours has `group_id` too (a device of ours that is linked again): the
    /// later of each setting stands.
    pub(super) fn merge_settings(&mut self, group_id: &str, other: &GroupRecord) {
        let Some(g) = self.groups.get_mut(group_id) else {
            return;
        };
        if other.set.name > g.set.name {
            g.name = other.name.clone();
            g.set.name = other.set.name.clone();
        }
        if other.set.timer > g.set.timer {
            g.disappearing_secs = other.disappearing_secs;
            g.set.timer = other.set.timer.clone();
        }
        if other.set.picture > g.set.picture {
            g.avatar = other.avatar.clone();
            g.set.picture = other.set.picture.clone();
        }
        for (id, theirs) in &other.set.pins {
            if g.set.pins.get(id).is_none_or(|p| p.set < theirs.set) {
                if let Some(m) = g.messages.iter_mut().find(|m| m.msg_id == *id) {
                    m.pinned = theirs.pin;
                }
                g.set.pins.insert(id.clone(), theirs.clone());
            }
        }
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
