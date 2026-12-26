//! Who is certainly not in a group any more. What goes on beside its messages, a running call, ends
//! for them.
//!
//! The lists the admin signs say it, and a member's own word that they left ([`Absent`] keeps
//! both). A list that lacks somebody can also be one that has them under another name and key, and
//! this device may not know yet that it is they. So nobody counts as gone whom a member could be:
//! by name, by key, by a name they had, as a device of theirs, nor anybody taken off by a list
//! that also has somebody new. (Members are added and removed by a list each.)

use super::*;

impl History {
    /// Those who are gone from `group_id`, as the group had them: a record of members and nothing
    /// else, to be asked like a group ([`member_speaking`](Self::member_speaking)).
    pub fn gone_from_group(&self, group_id: &str) -> GroupRecord {
        let mut gone = GroupRecord::default();
        let Some(group) = self.groups.get(group_id) else {
            return gone;
        };
        let somebody_new = |list: u64| group.absent.iter().any(|a| a.until == Some(list));
        let out = group.absent.iter().filter(|a| a.until.is_none());
        let out = out.filter(|a| !a.username.is_empty() && (a.left || !somebody_new(a.from)));
        let out = out.map(|a| GroupMember {
            username: a.username.clone(),
            identity_key: a.identity_key.clone(),
        });
        let still = |m: &GroupMember| group.members.iter().any(|now| self.may_be(m, now));
        let out = out.filter(|m| !self.is_ours(&m.identity_key) && !still(m));
        gone.members = out.collect();
        gone
    }

    /// Who of those `device` belongs to. `None` if it speaks for a member, or if it is not known
    /// whose it is.
    pub fn gone_with_device(&self, group_id: &str, device: &str) -> Option<GroupMember> {
        let group = self.groups.get(group_id)?;
        if self.is_ours(device) || self.member_speaking(group, device).is_some() {
            return None;
        }
        let gone = self.gone_from_group(group_id);
        self.member_speaking(&gone, device).cloned()
    }

    /// Why we are not in `group_id`, in the words of its thread; `None` if we are.
    pub fn why_out_ourselves(&self, group_id: &str) -> Option<&'static str> {
        let Some(group) = self.groups.get(group_id) else {
            return Some(known_names::LEFT);
        };
        let mut lines = group.messages.iter().rev().filter(|m| m.system);
        let removed = lines
            .find(|m| [known_names::REMOVED, known_names::LEFT].contains(&&*m.body))
            .is_some_and(|m| m.body == known_names::REMOVED);
        group.left.then_some(match removed {
            true => known_names::REMOVED,
            false => known_names::LEFT,
        })
    }

    /// Could `now`, a member, be `before`, whom the list lacks?
    fn may_be(&self, before: &GroupMember, now: &GroupMember) -> bool {
        let (was, is) = (before.identity_key.as_str(), now.identity_key.as_str());
        before.username == now.username
            || self.same_account(was, is)
            || self.same_account(is, was)
            || self.has_had_name(was, &now.username)
            || self.account_of(is) == Some(was)
            || self.account_of(was) == Some(is)
    }
}

#[cfg(test)]
#[path = "gone_tests.rs"]
mod tests;
