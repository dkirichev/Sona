//! Who left a group by themselves, and whether a list of its members lets them in again.
//!
//! Leaving is told by whoever leaves, a list is signed by the group's admin, and the two may cross:
//! a list that still has somebody who has left meanwhile was signed by an admin who had not heard
//! of it, or by one who knew and let them in again. Taken for the first it must not bring them
//! back, taken for the second it must. So:
//!
//! * **A leave says which list it belongs to**: the number of the last one that whoever left had
//!   ([`ChatPayload::GroupLeave`](crate::ChatPayload)).
//! * **A list says since which one each of its members is in the group** ([`Beside`]), and every
//!   device keeps that ([`GroupRecord::let_in`]). Whoever was let in after the list they left with
//!   is in the group; else the list has them because its admin had not heard, and they stay out,
//!   whichever of the two came first. [`History::judge_leaves`] is that rule, for the lists, and
//!   [`History::note_leave`] for the leaves.
//! * The admin's device signs one more list without them, for those who know nothing of this
//!   ([`History::left_since_signed`], `renewal`).
//! * Our own leave is kept by all of our devices: by the one it was made on, which has deleted the
//!   group ([`LeftGroup`]), and by the others, which show the group as left ([`KnownLeave`]). A
//!   list that lets us in again brings it back on all of them.
//!
//! What goes beside a list is not signed. It counts only from the device whose key signs the list
//! ([`History::is_admins`]), which could as well have signed another.
//!
//! Neither has to be said (v0.1.75 and before did not). A leave without a number belongs to the
//! list that is here as it arrives; a list without the times counts for whoever left with an earlier
//! one, and for ourselves only if our leave had a number.

use std::collections::BTreeMap;

use super::*;

/// How many groups that we left are remembered.
const LEFT_KEPT: usize = 500;
/// A leave numbered this far past the list that is here counts as one without a number.
const LISTS_AHEAD: u64 = 1_000;

/// What goes with a list of a group's members beside what is signed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beside {
    /// For each member, in the order of the list: the list that let them in. 0: they were there
    /// from the start, or it is not known.
    #[serde(default)]
    pub since: Vec<u64>,
    /// When the group's name, timer and picture were set.
    #[serde(default, skip_serializing_if = "SetTimes::is_empty")]
    pub set: SetTimes,
}

impl Beside {
    /// The list goes without the group's picture: it says nothing of it.
    pub(crate) fn without_picture(mut self) -> Self {
        self.set.picture = None;
        self
    }
}

/// Somebody on a group's list who left by themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownLeave {
    /// The key the list has them by.
    pub key: String,
    /// The list they left with.
    pub epoch: u64,
    /// They said so. Else it is the one that was here as their leave arrived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub said: bool,
}

/// A group that we left, and that is not here any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LeftGroup {
    group_id: String,
    /// The last list we had, and the key that signs the next.
    epoch: u64,
    admin_key: String,
}

impl GroupRecord {
    /// What goes with `epoch`, the list this group has.
    pub(super) fn beside(&self, epoch: &GroupEpoch) -> Beside {
        let since = |m: &kt_log::GroupMemberEntry| self.let_in.get(&m.identity_key).copied();
        Beside {
            since: epoch
                .members
                .iter()
                .map(|m| since(m).unwrap_or(0))
                .collect(),
            set: self.set.for_list(),
        }
    }
}

impl History {
    /// We leave `group_id` here now: with the list it has, if it has one.
    pub(super) fn we_leave(&mut self, group_id: &str) -> Option<u64> {
        let with = self.group_admin(group_id)?.epoch_seq;
        if let Some(key) = self.our_listed_key(group_id) {
            self.note_leave(group_id, &key, Some(with));
        }
        Some(with)
    }

    /// What goes with `epoch`, which is signed here, for a group that is as it is here now.
    pub(super) fn beside_of(&self, epoch: &GroupEpoch) -> Beside {
        let group = self.groups.get(&epoch.group_id);
        let since = |m: &kt_log::GroupMemberEntry| {
            let Some(g) = group else {
                return 0; // its first one
            };
            let before = g.members.iter().find(|b| self.same_person(b, m));
            before.map_or(epoch.seq, |b| {
                g.let_in.get(&b.identity_key).copied().unwrap_or(0)
            })
        };
        Beside {
            since: epoch.members.iter().map(since).collect(),
            set: group.map(|g| g.set.for_list()).unwrap_or_default(),
        }
    }

    /// Is `listed`, in a new list, who the list before had as `before`? (Under another key or name,
    /// maybe.)
    pub(super) fn same_person(
        &self,
        before: &GroupMember,
        listed: &kt_log::GroupMemberEntry,
    ) -> bool {
        before.username == listed.username
            || self.same_account(&before.identity_key, &listed.identity_key)
    }

    /// Is `device` the one that signed `epoch`, or signs the next? What it says beside the list
    /// counts.
    pub(super) fn is_admins(&self, device: &str, epoch: &GroupEpoch) -> bool {
        let pinned = self.group_admin(&epoch.group_id);
        device == epoch.admin_identity_key || pinned.is_some_and(|a| a.admin_identity_key == device)
    }

    /// What goes beside `epoch`, if it is of use: it has every member of the list.
    fn since(epoch: &GroupEpoch, beside: Option<&Beside>) -> Option<Vec<u64>> {
        let since = &beside?.since;
        let all = since.len() == epoch.members.len();
        all.then(|| since.iter().map(|s| (*s).min(epoch.seq)).collect())
    }

    /// `epoch` was just adopted, and its members are those of the group: not whoever left it with a
    /// list since which nobody let them in again. `before` is who was in the group until then.
    pub(super) fn judge_leaves(
        &mut self,
        epoch: &GroupEpoch,
        before: &[GroupMember],
        beside: Option<&Beside>,
    ) {
        let Some(g) = self.groups.get(&epoch.group_id) else {
            return;
        };
        let since = Self::since(epoch, beside);
        let (mut let_in, mut leaves, mut out) = (BTreeMap::new(), Vec::new(), Vec::new());
        for (n, m) in epoch.members.iter().enumerate() {
            let key = &m.identity_key;
            // (Not said: whoever was not in the group before was let in by this one.)
            let known = || match before.iter().find(|b| self.same_person(b, m)) {
                Some(b) => g.let_in.get(&b.identity_key).copied().unwrap_or(0),
                None if before.is_empty() => 0,
                None => epoch.seq,
            };
            let here_since = since.as_ref().map_or_else(known, |since| since[n]);
            if here_since > 0 {
                let_in.insert(key.clone(), here_since);
            }
            let mut left = g.leaves.iter();
            let Some(l) = left.find(|l| self.same_account(&l.key, key)) else {
                continue;
            };
            let ours = self.is_ours(key);
            let back = match &since {
                Some(since) => since[n] > l.epoch,
                None if l.said => epoch.seq > l.epoch,
                None => !ours,
            };
            if back {
                continue;
            }
            leaves.push(KnownLeave {
                key: key.clone(),
                ..l.clone()
            });
            if !ours {
                out.push(key.clone());
            }
        }
        let g = self.groups.get_mut(&epoch.group_id);
        let g = g.expect("looked at above");
        (g.let_in, g.leaves) = (let_in, leaves);
        g.members.retain(|m| !out.contains(&m.identity_key));
    }

    /// Whoever `group_id` lists by `key` left it, with the list numbered `said` if they say so.
    /// False if they were let in again since: then that is long over.
    pub(super) fn note_leave(&mut self, group_id: &str, key: &str, said: Option<u64>) -> bool {
        let Some(g) = self.groups.get_mut(group_id) else {
            return true;
        };
        let here = g.admin.as_ref().map_or(0, |a| a.epoch_seq);
        // (Lists may be under way to us, but not that many: no list to come would let them in.)
        let said = said.filter(|epoch| *epoch <= here.saturating_add(LISTS_AHEAD));
        let let_in = g.let_in.get(key).copied().unwrap_or(0);
        if said.is_some_and(|epoch| let_in > epoch) {
            return false;
        }
        let mut leave = KnownLeave {
            key: key.to_string(),
            epoch: said.unwrap_or(here),
            said: said.is_some(),
        };
        if let Some(at) = g.leaves.iter().position(|l| l.key == key) {
            let before = g.leaves.remove(at);
            if before.said && before.epoch >= leave.epoch {
                leave = before;
            }
        }
        g.leaves.push(leave);
        true
    }

    /// The key by which `group_id` lists us.
    pub(super) fn our_listed_key(&self, group_id: &str) -> Option<String> {
        let mut members = self.groups.get(group_id)?.members.iter();
        let us = members.find(|m| self.has_our_key(m));
        us.map(|m| m.identity_key.clone())
    }

    /// We are in `group`: it lists us, and we have not left it.
    pub(super) fn we_are_in(&self, group: &GroupRecord) -> bool {
        self.lists_us(&group.members) && !group.leaves.iter().any(|l| self.is_ours(&l.key))
    }

    /// We left `group_id` on a device of an older build, or this one was of one then: it does not
    /// say with which list. That was the one that is here, or one before it.
    pub(super) fn note_we_left(&mut self, group_id: &str) {
        let left = |g: &GroupRecord| g.left && self.we_are_in(g);
        if self.groups.get(group_id).is_some_and(left) {
            if let Some(key) = self.our_listed_key(group_id) {
                self.note_leave(group_id, &key, None);
            }
        }
    }

    /// Somebody has left `group_id` whom its list, signed here, still has: without word of when, or
    /// with one before it. Members of an older build may have heard of that before they had the
    /// list, and have them back by it.
    pub(super) fn left_since_signed(&self, group: &GroupRecord) -> Vec<String> {
        let signed = group.admin.as_ref().map_or(0, |a| a.epoch_seq);
        let since = |l: &&KnownLeave| !l.said || l.epoch < signed;
        let leaves = group.leaves.iter().filter(since);
        let leaves = leaves.filter(|l| !self.is_ours(&l.key));
        leaves.map(|l| l.key.clone()).collect()
    }

    /// `group_id` is about to be deleted here: if we have left it, on this device or on another,
    /// that is remembered.
    pub(super) fn remember_left(&mut self, group_id: &str) {
        self.note_we_left(group_id);
        let group = self.groups.get(group_id);
        let Some((g, admin)) = group.and_then(|g| Some((g, g.admin.as_ref()?))) else {
            return;
        };
        let Some(ours) = g.leaves.iter().find(|l| self.is_ours(&l.key)) else {
            return;
        };
        let left = LeftGroup {
            group_id: group_id.to_string(),
            epoch: ours.epoch,
            admin_key: admin.admin_key.clone(),
        };
        self.left_groups.retain(|l| l.group_id != group_id);
        if self.left_groups.len() >= LEFT_KEPT {
            self.left_groups.remove(0);
        }
        self.left_groups.push(left);
    }

    /// Did we leave `group_id`, which is not here any more?
    pub(super) fn has_left(&self, group_id: &str) -> bool {
        self.left_groups.iter().any(|l| l.group_id == group_id)
    }

    /// Another device of ours deleted `group_id`, which had `list` there, and we had `left` it. So
    /// it goes here too, unless we were let in again since. That we left may be told by another
    /// way, and later: it is remembered now.
    pub(super) fn group_gone_elsewhere(&mut self, group_id: &str, list: Option<u64>, left: bool) {
        if let Some(us) = self.our_listed_key(group_id) {
            let since = self.groups.get(group_id).and_then(|g| g.let_in.get(&us));
            if list.is_some() && since > list.as_ref() {
                return;
            }
            if left {
                self.note_leave(group_id, &us, list);
            }
        }
        self.delete_group(group_id);
    }

    /// Did we leave the group of `epoch`, which is not here any more, and is this list no word that
    /// we were let in again? While nobody was told yet that we left, it is not either: we leave
    /// with this list then.
    pub(super) fn stays_left(&mut self, epoch: &GroupEpoch, beside: Option<&Beside>) -> bool {
        let untold = self.leaves(&epoch.group_id);
        let Some(at) = self
            .left_groups
            .iter()
            .position(|l| l.group_id == epoch.group_id)
        else {
            return untold; // of an older build
        };
        let left = &self.left_groups[at];
        if untold {
            if epoch.verify_succession(left.epoch, &left.admin_key).is_ok() {
                self.leave_with(&epoch.group_id, epoch.seq);
                let left = &mut self.left_groups[at];
                (left.epoch, left.admin_key) = (epoch.seq, epoch.admin_key.clone());
            }
            return true;
        }
        let ours = |m: &kt_log::GroupMemberEntry| self.is_ours(&m.identity_key);
        let us = epoch.members.iter().position(ours);
        let back = us.is_some_and(|us| match Self::since(epoch, beside) {
            Some(since) => since[us] > left.epoch,
            None => epoch.seq > left.epoch,
        });
        if back {
            self.left_groups.remove(at);
        }
        !back
    }

    /// Another history of ours has `group`, which we left on this device: is that from before?
    pub(super) fn left_here(&self, group_id: &str, group: &GroupRecord) -> bool {
        let mut left = self.left_groups.iter();
        let Some(left) = left.find(|l| l.group_id == group_id) else {
            return false;
        };
        let us = group.members.iter().find(|m| self.has_our_key(m));
        let since = us.and_then(|m| group.let_in.get(&m.identity_key));
        since.copied().unwrap_or(0) <= left.epoch
    }
}

#[cfg(test)]
#[path = "leaves_tests.rs"]
mod tests;
