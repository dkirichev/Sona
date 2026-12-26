//! Who in a group has a message of ours: whom an edit or a deletion of it goes to, and whom a
//! message goes to that was written a while ago.
//!
//! A message goes to the members its author saw as they wrote it. Somebody who is let in after that
//! does not get it, however long it waits here ([`Unsent::not_for`]), and hears nothing of it
//! later: not what it was changed to, and not that it was deleted. So each message of ours keeps
//! the number of the list of members it was written under ([`StoredMessage::epoch`]; our other
//! devices are told it with their copy), and the group in which lists a member was not
//! ([`Absent`]). A list signed by somebody else counts like one signed here: which came first, the
//! message or the newcomer, is what this device knew when the user wrote.
//!
//! A message from before this was noted counts as older than all lists: it is not told of to
//! whoever has been let in for the first time since.
//!
//! A group from before there were signed lists has no numbers: everybody in it is told.

use super::*;

/// A time in which a member was not in the group, by the numbers of its lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Absent {
    /// Their account's identity key.
    pub identity_key: String,
    /// The name the group showed them under as they went.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// The first list without them (0: they had not been in the group before, for all we know)…
    pub from: u64,
    /// …and the one that let them in. `None`: they are out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// They left by themselves, while `from` was the list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
}

/// Does a member have a message of ours?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Had {
    Yes,
    No,
    /// They left while the list it was written under counted: before it, or after.
    Unknown,
}

impl History {
    /// The number of the list of members `group_id` has now.
    pub(super) fn list_of(&self, group_id: &str) -> Option<u64> {
        self.group_admin(group_id).map(|admin| admin.epoch_seq)
    }

    /// Our message `msg_id` to `group_id` was written under the list `epoch`, or, as far as
    /// anybody says, under the one there is now.
    pub(super) fn written_under(&mut self, group_id: &str, msg_id: &str, epoch: Option<u64>) {
        let epoch = epoch.or_else(|| self.list_of(group_id));
        let messages = self.groups.get_mut(group_id).map(|g| &mut g.messages);
        let m = messages.and_then(|all| all.iter_mut().rev().find(|m| m.msg_id == msg_id));
        if let Some(m) = m.filter(|m| m.epoch.is_none()) {
            m.epoch = epoch;
        }
    }

    /// `group_id` has taken over another list than the one with the members `before`. What was
    /// written there until now, and is not out, is not for those it lets in. (Whoever has another
    /// key or name in it is nobody new.)
    pub(super) fn members_changed(&mut self, group_id: &str, before: &[GroupMember]) {
        let (Some(group), Some(list)) = (self.groups.get(group_id), self.list_of(group_id)) else {
            return;
        };
        let nobody_of = |one: &GroupMember, others: &[GroupMember]| {
            !others.iter().any(|m| {
                m.username == one.username
                    || self.same_account(&m.identity_key, &one.identity_key)
                    || self.same_account(&one.identity_key, &m.identity_key)
            })
        };
        let keys_of = |these: &[GroupMember], others: &[GroupMember]| -> Vec<String> {
            let gone = these.iter().filter(|m| nobody_of(m, others));
            gone.map(|m| m.identity_key.clone()).collect()
        };
        let again = |m: &GroupMember| {
            let mut had = before.iter().filter(|b| b.username == m.username);
            had.find(|b| b.identity_key != m.identity_key)
                .map(|b| (b.identity_key.clone(), m.identity_key.clone()))
        };
        let other_keys: Vec<_> = group.members.iter().filter_map(again).collect();
        let new = keys_of(&group.members, before);
        let gone = before.iter().filter(|m| nobody_of(m, &group.members));
        let gone: Vec<GroupMember> = gone.cloned().collect();
        let absent = self.groups.get_mut(group_id).map(|g| &mut g.absent);
        for a in absent.into_iter().flatten() {
            if let Some((_, now)) = other_keys.iter().find(|(old, _)| *old == a.identity_key) {
                a.identity_key = now.clone();
            }
        }
        for m in self.unsent.iter_mut().filter(|m| m.convo == group_id) {
            m.not_for.extend(new.iter().cloned());
        }
        for key in new {
            let out = self.out_of(group_id, &key);
            let group = self.groups.get_mut(group_id).expect("looked at above");
            match out {
                Some(at) => group.absent[at].until = Some(list),
                None => group.absent.push(Absent {
                    identity_key: key,
                    username: String::new(),
                    from: 0,
                    until: Some(list),
                    left: false,
                }),
            }
        }
        for member in gone {
            self.is_out(group_id, member, list, false);
        }
    }

    /// `member` of `group_id` left, and is not among its members any more: with the list
    /// numbered `said`, if they say so, else with the one there is now.
    pub(super) fn member_left(&mut self, group_id: &str, member: GroupMember, said: Option<u64>) {
        if let Some(list) = self.list_of(group_id) {
            let with = said.map_or(list, |said| said.min(list));
            self.is_out(group_id, member, with, true);
        }
    }

    fn is_out(&mut self, group_id: &str, member: GroupMember, from: u64, left: bool) {
        let GroupMember {
            username,
            identity_key,
        } = member;
        if self.out_of(group_id, &identity_key).is_some() {
            return;
        }
        if let Some(group) = self.groups.get_mut(group_id) {
            group.absent.push(Absent {
                identity_key,
                username,
                from,
                until: None,
                left,
            });
        }
    }

    /// Where it stands that `key` is out of `group_id` now.
    fn out_of(&self, group_id: &str, key: &str) -> Option<usize> {
        let absent = &self.groups.get(group_id)?.absent;
        absent
            .iter()
            .rposition(|a| a.until.is_none() && self.same_account(&a.identity_key, key))
    }

    /// Does the member `key` of `group_id` have our message `msg_id`?
    pub(super) fn had(&self, group_id: &str, msg_id: &str, key: &str) -> Had {
        let Some(group) = self.groups.get(group_id) else {
            return Had::Yes;
        };
        let m = group.messages.iter().rev().find(|m| m.msg_id == msg_id);
        let list = m.and_then(|m| m.epoch).unwrap_or(0);
        let there = |a: &&Absent| {
            a.from <= list
                && a.until.is_none_or(|until| list < until)
                && self.same_account(&a.identity_key, key)
        };
        match group.absent.iter().find(there) {
            None => Had::Yes,
            Some(a) if a.left && a.from == list => Had::Unknown,
            Some(_) => Had::No,
        }
    }
}

#[cfg(test)]
#[path = "had_tests.rs"]
mod tests;
