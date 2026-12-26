//! Whose device signs a group's list, and when it signs a new one by itself.
//!
//! A group's list is a chain of epochs, each signed by the admin the one before it names: by that
//! account's signing key, which one device holds. So that device, and no other, keeps the list
//! right without being asked to ([`History::new_list`]):
//!
//! * a member (or the admin) goes by another username now than the list has: signed anew with
//!   that name, and with their key of now if that changed too;
//! * the primary role of the admin's account moved to another device. The key that signs is
//!   still the earlier device's, so it is that one that hands the group over: it signs the account
//!   in with the key pair it has now, and signs nothing after that. (A group made on a linked
//!   device has that device's key, which never was the account's: it stays there.)
//! * somebody left, and the list was signed before that was read here: whoever is of an older build
//!   may have them back by it (`leaves`).
//!
//! Nothing here is certain enough to sign: key transparency is asked once more first
//! (`Client::confirm_list`). A key that moved alone is no reason for a new list: whoever sends to
//! the group finds the way from the listed key to the present one (`multidevice::members`).

use super::*;

/// Where the key is that signs a group's next list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminKey {
    /// On this device.
    Here,
    /// Our account is the admin: on its primary device.
    OnPrimary,
    /// Our account is the admin: on the linked device that was its primary when the list was
    /// signed. It hands the group over once it runs.
    OnEarlier,
    /// Our account is the admin: on another linked device, which made the group.
    OnLinked,
    /// Our account is the admin, with the key of a device that is not linked any more. Nobody
    /// can change the list.
    Gone,
    /// The admin is somebody else, or there is none.
    Elsewhere,
}

/// A list to sign: what it says otherwise than the one before is to be confirmed first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewList {
    pub group_id: String,
    pub members: Vec<GroupMember>,
    /// Those of `members` who have another name (or key) than in the list before, with what is
    /// known here of the key.
    pub changed: Vec<Listed>,
    /// Our account, whose primary role is another device's by now: the list is signed over to it.
    pub hands_over: Option<GroupMember>,
    /// This device's key is known to have been the account's: only then is there something to hand
    /// over.
    pub was_account: bool,
    /// The keys of those who left, and are on the list before.
    pub without: Vec<String>,
}

impl History {
    /// Where the key is that signs the next list of `group_id`. `identity_key` and `signing_key`:
    /// this device's; `username`: our account's.
    pub fn admin_key(
        &self,
        group_id: &str,
        identity_key: &str,
        signing_key: &str,
        username: &str,
    ) -> AdminKey {
        let Some(group) = self.groups.get(group_id) else {
            return AdminKey::Elsewhere;
        };
        let Some(admin) = &group.admin else {
            return AdminKey::Elsewhere;
        };
        let key = admin.admin_identity_key.as_str();
        if admin.admin_key == signing_key && key == identity_key {
            return AdminKey::Here;
        }
        if self.self_primary_key.as_deref() == Some(key) && key != identity_key {
            return AdminKey::OnPrimary;
        }
        if self.is_own_device(key) && key != identity_key {
            return match self.was_bound(username, key) {
                true => AdminKey::OnEarlier,
                false => AdminKey::OnLinked,
            };
        }
        let mut members = group.members.iter();
        let ours = members.any(|m| m.identity_key == key && self.is_me(m, username));
        if ours && key != identity_key {
            return AdminKey::Gone;
        }
        AdminKey::Elsewhere
    }

    /// The names of the groups (not left) whose list only the device with the key `key` can
    /// change.
    pub fn groups_run_by(&self, key: &str) -> Vec<String> {
        let run = |g: &&GroupRecord| {
            let admin = g.admin.as_ref();
            !g.left && admin.is_some_and(|a| a.admin_identity_key == key)
        };
        let mut names: Vec<String> = self
            .groups
            .values()
            .filter(run)
            .map(|g| g.name.clone())
            .collect();
        names.sort();
        names
    }

    /// `members` for a list that is signed for another reason than their names: each under the name
    /// the list before has. What they go by now is confirmed first, and goes into a list of its own
    /// ([`new_list`](Self::new_list)), with the key it is bound to.
    pub fn as_signed(&self, group_id: &str, members: &[GroupMember]) -> Vec<GroupMember> {
        let group = self.groups.get(group_id);
        let signed = |m: &GroupMember| group?.signed_name(&m.identity_key).map(str::to_string);
        let one = |m: &GroupMember| GroupMember {
            username: signed(m).unwrap_or_else(|| m.username.clone()),
            identity_key: m.identity_key.clone(),
        };
        members.iter().map(one).collect()
    }

    /// `members`, and `member` among them, with the key their account has now, if the list has one
    /// they handed on since.
    pub fn with_present_key(
        &self,
        members: &[GroupMember],
        member: &GroupMember,
    ) -> (Vec<GroupMember>, GroupMember) {
        let mut now = member.clone();
        if let Some(key) = self.handed_on.get(&member.identity_key) {
            let bound = self.name_bound_to(&member.username, key);
            if bound && members.iter().all(|m| m.identity_key != *key) {
                now.identity_key = key.clone();
            }
        }
        let same = |m: &GroupMember| m.identity_key == member.identity_key;
        let one = |m: &GroupMember| if same(m) { now.clone() } else { m.clone() };
        (members.iter().map(one).collect(), now)
    }

    /// The groups whose list this device is to sign anew, if any.
    pub fn lists_to_sign(
        &self,
        identity_key: &str,
        signing_key: &str,
        username: &str,
    ) -> Vec<NewList> {
        let mut ids: Vec<&String> = self.groups.keys().collect();
        ids.sort();
        ids.into_iter()
            .filter_map(|id| self.new_list(id, identity_key, signing_key, username))
            .collect()
    }

    /// The list this device is to sign for `group_id`, if the one it has is out of date and the
    /// key that signs it is here. Not while its names are held.
    pub fn new_list(
        &self,
        group_id: &str,
        identity_key: &str,
        signing_key: &str,
        username: &str,
    ) -> Option<NewList> {
        let group = self.groups.get(group_id)?;
        if group.listed_as.is_empty() && self.is_primary_device() && group.leaves.is_empty() {
            return None; // as nearly always
        }
        let without = self.left_since_signed(group);
        if group.left
            || self.names_held.contains(group_id)
            || self.admin_key(group_id, identity_key, signing_key, username) != AdminKey::Here
        {
            return None;
        }
        let account = self.self_primary_key.as_deref();
        let account = account
            .filter(|now| !self.is_primary_device() && *now != identity_key)
            .filter(|_| !self.never_primary);
        if account.is_none() && group.listed_as.is_empty() && without.is_empty() {
            return None;
        }
        let mut members = group.members.clone();
        let mut hands_over = None;
        if let Some(now) = account {
            let us = GroupMember {
                username: username.to_string(),
                identity_key: now.to_string(),
            };
            members.retain(|m| m.identity_key != now);
            *members
                .iter_mut()
                .find(|m| m.identity_key == identity_key)? = us.clone();
            hands_over = Some(us);
        }
        let mut changed = Vec::new();
        for at in 0..members.len() {
            let m = members[at].clone();
            let signed = group.signed_name(&m.identity_key);
            if hands_over.as_ref() == Some(&m) || signed == Some(&m.username) {
                continue;
            }
            if m.identity_key == identity_key {
                changed.push(self.listed(&m)); // us, who changed the name
                continue;
            }
            let keys = [self.handed_on.get(&m.identity_key), Some(&m.identity_key)];
            let bound = |key: &&String| self.name_bound_to(&m.username, key);
            let now = keys.into_iter().flatten().find(bound);
            let twice = |key: &String| members.iter().any(|o| o != &m && o.identity_key == *key);
            // (Listed twice: which of the two is to go is for the admin to say. Bound to neither,
            // as last looked up: it is to be looked up again.)
            let Some(now) = now.filter(|key| !twice(key)).cloned() else {
                members[at].username = signed.unwrap_or(&m.username).to_string();
                continue;
            };
            members[at].identity_key = now;
            changed.push(self.listed(&members[at]));
        }
        (hands_over.is_some() || !changed.is_empty() || !without.is_empty()).then(|| NewList {
            group_id: group_id.to_string(),
            members,
            changed,
            hands_over,
            was_account: self.was_bound(username, identity_key),
            without,
        })
    }

    /// Key transparency says that this device's key never was our account's: the groups that have
    /// it were made on this device, and stay with it. (Asked again after an unlock.)
    pub fn note_never_primary(&mut self) {
        self.never_primary = true;
    }
}
