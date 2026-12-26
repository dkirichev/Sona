//! What people go by, known by their keys.
//!
//! A group's signed list has each member's username and key. **The key says who it is; the
//! username only how they are reached and shown**, and they may have changed it since the list was
//! signed. So the names of a group's members here are the ones known for their keys now
//! ([`History::show_names`]), whatever the list says, until the group's admin has signed a list
//! that says the same (`renewal`).
//!
//! A name is known for a key when both of these hold: key transparency binds the name to it, and
//! the key's holder uses it (their own word, or the name a contact is filed under) or the pair of
//! keys the name is bound to is known to be theirs. The names a key had before are kept too: a
//! list that has one of them is out of date, one with a name not known here may be newer than what
//! is known here, so the name is looked up ([`History::names_to_remember`]).

use super::claims::{bound_pair, listed};
use super::*;
use crate::multidevice::ResolvedDevices;

/// Names kept for one key, the one it goes by now last.
const NAMES_KEPT: usize = 8;
/// Keys whose names are kept; of those in no group and of no contact the excess goes.
const KEYS_KEPT: usize = 1024;

/// What a group's thread says when we go, or come back.
pub(super) const REMOVED: &str = "You were removed from the group";
pub(super) const LEFT: &str = "You left the group";
pub(super) const CREATED: &str = "You created the group";
pub(super) const ADDED: &str = "You were added to the group";
pub(super) const ADDED_BACK: &str = "You were added back to the group";

/// How long after an admin was told of our username they are told again.
const TELL_AGAIN_SECS: u64 = 24 * 3600;

/// A member whose key in the group's list was replaced: what they sent before is theirs once it
/// is known that they handed the one on to the other themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replaced {
    /// The name the list had them under.
    pub username: String,
    pub from: String,
    pub to: String,
    /// It was asked, and nobody could tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unproven: bool,
}

impl History {
    /// The name the holder of `key` is known to go by now, if they are known to have changed it.
    pub fn present_name(&self, key: &str) -> Option<&str> {
        self.known_names.get(key)?.last().map(String::as_str)
    }

    /// Is `name` one that the holder of `key` has, or had?
    pub(super) fn has_had_name(&self, key: &str, name: &str) -> bool {
        self.known_names
            .get(key)
            .is_some_and(|names| names.iter().any(|n| n == name))
    }

    fn formerly(&self, key: &str, name: &str) -> bool {
        self.has_had_name(key, name) && self.present_name(key) != Some(name)
    }

    fn note_former_name(&mut self, key: &str, name: &str) {
        let names = self.known_names.entry(key.to_string()).or_default();
        if !names.iter().any(|n| n == name) {
            names.insert(0, name.to_string());
        }
    }

    /// Whoever is known here by the key `known` has the key `key` now (the same one, as a rule)
    /// and goes by `name`: the groups that list them show it. Only for what is certain (see
    /// the module docs).
    pub(super) fn note_present_name(&mut self, known: &str, key: &str, name: &str) {
        let rows = self.contacts.iter();
        let rows = rows.filter(|(_, pin)| pin.identity_key == known && pin.request.is_none());
        let mut before: Vec<String> = rows.map(|(row, _)| row.clone()).collect();
        for group in self.groups.values() {
            before.extend(group.signed_name(known).map(str::to_string));
        }
        if known == key && before.iter().all(|b| b == name) && !self.known_names.contains_key(key) {
            return; // what everything here says anyway
        }
        for key in [known, key] {
            for former in before.iter().filter(|b| *b != name) {
                self.note_former_name(key, former);
            }
            let names = self.known_names.entry(key.to_string()).or_default();
            names.retain(|n| n != name);
            names.push(name.to_string());
            if names.len() > NAMES_KEPT {
                names.remove(0);
            }
        }
        self.trim_known_names();
        self.note_handed_on(known, key);
        self.show_names();
    }

    fn trim_known_names(&mut self) {
        let excess = self.known_names.len().saturating_sub(KEYS_KEPT);
        if excess == 0 {
            return;
        }
        let mut members = HashSet::new();
        for group in self.groups.values() {
            members.extend(group.members.iter().map(|m| m.identity_key.as_str()));
        }
        members.extend(self.contacts.values().map(|pin| pin.identity_key.as_str()));
        members.extend(self.self_primary_key.as_deref());
        let gone = self.known_names.keys();
        let gone = gone.filter(|key| !members.contains(key.as_str()));
        let gone: Vec<String> = gone.take(excess).cloned().collect();
        for key in gone {
            self.known_names.remove(&key);
        }
    }

    /// Our own account goes by `username`: said at every unlock, and after a change.
    pub fn note_own_name(&mut self, username: &str) {
        let Some(me) = self.self_primary_key.clone() else {
            return;
        };
        let ours = |m: &&GroupMember| self.is_ours(&m.identity_key);
        let members = self.groups.values().flat_map(|g| &g.members).filter(ours);
        let mut listed: Vec<String> = members.map(|m| m.identity_key.clone()).collect();
        listed.push(me.clone());
        listed.sort();
        listed.dedup();
        for key in listed {
            self.note_present_name(&key, &me, username);
        }
    }

    /// `name` was looked up: its owner gave it up (`now` is `None`), or it is bound to the key
    /// `now`. Whoever is listed under it with another key, and known to go by another name, is
    /// shown under that one.
    pub fn note_name_given_up(&mut self, name: &str, now: Option<&str>) {
        let known = |m: &&GroupMember| {
            self.known_names.contains_key(&m.identity_key)
                && now.is_none_or(|now| !self.same_account(&m.identity_key, now))
        };
        let members = self.groups.values().flat_map(|g| &g.members);
        let listed = members.filter(|m| m.username == name).filter(known);
        let listed: HashSet<String> = listed.map(|m| m.identity_key.clone()).collect();
        for key in &listed {
            let Some(names) = self.known_names.get_mut(key) else {
                continue;
            };
            names.retain(|n| n != name);
            if names.is_empty() {
                self.known_names.remove(key);
            } else {
                names.insert(0, name.to_string());
            }
        }
        if !listed.is_empty() {
            self.show_names();
        }
    }

    /// Whom `name`, which key transparency binds to `resolved`'s key, belongs to among the
    /// members of our groups: the keys they are listed by.
    pub(super) fn members_called(&self, name: &str, resolved: &ResolvedDevices) -> Vec<String> {
        let (key, signer) = bound_pair(resolved);
        let known = self.pair_known(key, signer);
        if signer.is_empty() || self.is_ours(key) || known == Some(false) {
            return Vec::new();
        }
        let theirs = |device: &str| device == key || self.account_of(device) == Some(key);
        let mut said = self.introduced.iter().filter(|(_, said)| *said == name);
        let says = said.any(|(device, _)| theirs(device));
        let uses = says || self.accepted_key(name) == Some(key) || known == Some(true);
        let mut found = Vec::new();
        for group in self.groups.values().filter(|g| !g.left) {
            for m in &group.members {
                let listed = m.identity_key.as_str();
                let theirs = if self.same_account(listed, key) {
                    uses || m.username == name
                } else {
                    // A linked device of theirs that has the primary role now said so itself.
                    says && self.speaks_as(group, key, m)
                };
                if theirs && !found.contains(&m.identity_key) {
                    found.push(m.identity_key.clone());
                }
            }
        }
        found
    }

    fn speaks_as(&self, group: &GroupRecord, device: &str, member: &GroupMember) -> bool {
        let speaking = self.member_speaking(group, device);
        speaking.is_some_and(|m| m.identity_key == member.identity_key)
    }

    /// Names worth looking up for the members of our groups: what they, or a contact's row, say
    /// they go by and the group does not show; and what a list says that is not known here, of
    /// somebody whose name is.
    pub(super) fn member_names_to_look_up(&self) -> Vec<String> {
        let groups = self.groups.values().filter(|g| !g.left);
        let mut listed: HashMap<&str, Vec<&str>> = HashMap::new(); // key to names shown
        for m in groups.flat_map(|g| &g.members) {
            let shown = listed.entry(m.identity_key.as_str()).or_default();
            if !shown.contains(&m.username.as_str()) {
                shown.push(&m.username);
            }
        }
        if let Some(me) = &self.self_primary_key {
            listed.retain(|key, _| *key != me && !self.is_ours(key));
        }
        if listed.is_empty() {
            return Vec::new();
        }
        let news = |key: &str, name: &str| {
            let shown = listed.get(key);
            shown.is_some_and(|shown| shown.iter().any(|s| *s != name)) && !self.formerly(key, name)
        };
        let mut names: Vec<String> = Vec::new();
        for (device, said) in &self.introduced {
            let account = self.account_of(device);
            let before = self.handed_on.iter();
            let before = before.filter(|(_, to)| Some(to.as_str()) == account || *to == device);
            let mut keys = [Some(device.as_str()), account].into_iter().flatten();
            if keys.any(|key| news(key, said)) || before.map(|(k, _)| k).any(|k| news(k, said)) {
                names.push(said.clone());
            }
        }
        for (row, pin) in &self.contacts {
            if pin.request.is_none() && news(&pin.identity_key, row) {
                names.push(row.clone());
            }
        }
        // What a list says of somebody whose names are known, and is none of them.
        for (key, shown) in &listed {
            if self.known_names.contains_key(*key) {
                let new = shown.iter().filter(|name| !self.has_had_name(key, name));
                names.extend(new.map(|name| name.to_string()));
            }
        }
        names
    }

    /// Does one of our groups list `key` itself? Then nothing is to be looked up to tell whose it
    /// is there.
    pub(super) fn listed_key(&self, key: &str) -> bool {
        let groups = self.groups.values().filter(|g| !g.left);
        let mut members = groups.flat_map(|g| &g.members);
        members.any(|m| m.identity_key == key)
    }

    /// Does a member of one of our groups say they go by `name` now, or is it known to be, or to
    /// have been, theirs? (Not whether it is.)
    pub(super) fn member_says(&self, name: &str) -> bool {
        let members = || self.groups.values().filter(|g| !g.left);
        members().flat_map(|g| &g.members).any(|m| {
            let key = &m.identity_key;
            self.introduced.get(key).is_some_and(|said| said == name)
                || self.has_had_name(key, name)
        })
    }

    /// Show the members of every group under the names they are known to go by now. A group
    /// whose names are held ([`hold_names`](Self::hold_names)) stays as it is.
    pub fn show_names(&mut self) -> bool {
        let mut changed = false;
        for (id, group) in &mut self.groups {
            if self.names_held.contains(id) {
                continue;
            }
            for at in 0..group.members.len() {
                let key = group.members[at].identity_key.clone();
                let signed = group.signed_name(&key).unwrap_or_default().to_string();
                let names = self.known_names.get(&key);
                let known = names.filter(|names| names.contains(&signed));
                let now = known.and_then(|names| names.last()).unwrap_or(&signed);
                changed |= group.members[at].username != *now;
                group.show(at, now.clone(), signed.clone());
            }
            let members = &group.members;
            group
                .listed_as
                .retain(|l| members.iter().any(|m| m.identity_key == l.identity_key));
        }
        changed
    }

    /// The names shown in these groups, and in no others, stay as they are for now: a call runs
    /// there, and it knows its members by them. Returns whether a name changed that was held
    /// until now.
    pub fn hold_names(&mut self, groups: &[&str]) -> bool {
        if self.names_held.len() == groups.len()
            && groups.iter().all(|id| self.names_held.contains(*id))
        {
            return false;
        }
        self.names_held = groups.iter().map(|id| id.to_string()).collect();
        self.show_names()
    }

    /// A group whose list has us, by a key of ours not known for that when the list came, was
    /// marked as one we were removed from: we are in it. (Not one we left ourselves.)
    pub(super) fn stay_where_listed(&mut self) {
        let removed = |g: &GroupRecord| {
            let mut lines = g.messages.iter().rev().filter(|m| m.system);
            let word = lines.find(|m| [REMOVED, LEFT, ADDED_BACK].contains(&&*m.body));
            word.is_some_and(|m| m.body == REMOVED)
        };
        let groups = self.groups.iter().filter(|(_, g)| g.left && removed(g));
        let ours = groups.filter(|(_, g)| self.lists_us(&g.members));
        let ids: Vec<String> = ours.map(|(id, _)| id.clone()).collect();
        for id in ids {
            self.set_group_left(&id, false);
        }
    }

    /// `group_id` has a new list. `before` is the one it had: each member as shown here, and with
    /// the name that list had for them.
    pub(super) fn list_adopted(&mut self, group_id: &str, before: &[(GroupMember, String)]) {
        let Some(group) = self.groups.get(group_id) else {
            return;
        };
        let new = |m: &&GroupMember| {
            let mut old = before.iter();
            old.all(|(b, _)| b.identity_key != m.identity_key)
        };
        let mut replaced = Vec::new();
        for (old, signed) in before {
            let from = &old.identity_key;
            if group.members.iter().any(|m| m.identity_key == *from) {
                continue;
            }
            let same = |m: &&GroupMember| {
                self.same_account(from, &m.identity_key)
                    || [&old.username, signed].contains(&&m.username)
                    || self.has_had_name(from, &m.username)
            };
            if let Some(now) = group.members.iter().filter(new).find(same) {
                replaced.push(Replaced {
                    username: signed.clone(),
                    from: from.clone(),
                    to: now.identity_key.clone(),
                    unproven: false,
                });
            }
        }
        for r in replaced {
            if self.same_account(&r.from, &r.to) {
                self.carry_in_group(group_id, &r.from, &r.to);
            } else if let Some(group) = self.groups.get_mut(group_id) {
                group.replaced.retain(|other| other.from != r.from);
                group.replaced.push(r);
            }
        }
        if self.names_held.contains(group_id) {
            let group = self.groups.get_mut(group_id).expect("looked at above");
            for at in 0..group.members.len() {
                let signed = group.members[at].username.clone();
                let mut old = before.iter().map(|(b, _)| b);
                let old = old.find(|b| b.identity_key == group.members[at].identity_key);
                if let Some(shown) = old.map(|b| b.username.clone()) {
                    group.show(at, shown, signed);
                }
            }
        }
        self.show_names();
    }

    /// What the holder of `from` sent to `group_id` is `to`'s, who is listed there now.
    fn carry_in_group(&mut self, group_id: &str, from: &str, to: &str) {
        let Some(group) = self.groups.get_mut(group_id) else {
            return;
        };
        group.replaced.retain(|r| r.from != from);
        for message in &mut group.messages {
            if message.sender.as_deref() == Some(from) {
                message.sender = Some(to.to_string());
            }
            for reaction in &mut message.reactions {
                if reaction.reactor == from {
                    reaction.reactor = to.to_string();
                }
            }
        }
    }

    /// The holder of `from` handed their key on to `to`: in every group that lists `to` in its
    /// place, what the one sent is the other's.
    pub(super) fn carry_in_groups(&mut self, from: &str, to: &str) {
        let lists = |g: &GroupRecord, key: &str| g.members.iter().any(|m| m.identity_key == key);
        let groups = self.groups.iter();
        let ids: Vec<String> = groups
            .filter(|(_, g)| lists(g, to) && !lists(g, from))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.carry_in_group(&id, from, to);
        }
    }

    /// Members whose key a new list replaced, and it is not known yet whether it was they who
    /// handed it on (`Client::handed_on` asks). And whether a group that lists us, `username`, by
    /// name only has us by a key our account had before.
    pub fn replaced_members(&self, username: &str) -> Vec<KeyChange> {
        let groups = self.groups.values().filter(|g| !g.left);
        let mut questions = Vec::new();
        if let Some(me) = &self.self_primary_key {
            for group in groups.clone().filter(|g| !self.lists_us(&g.members)) {
                let named = |m: &&GroupMember| self.is_me(m, username);
                if let Some(m) = group.members.iter().find(named) {
                    let question = self.key_change(username, &m.identity_key, me);
                    questions.extend(question.filter(|q| !self.asked_lately(&q.question())));
                }
            }
        }
        for r in groups.flat_map(|g| &g.replaced).filter(|r| !r.unproven) {
            let question = self.key_change(&r.username, &r.from, &r.to);
            if let Some(question) = question.filter(|q| !self.asked_lately(&q.question())) {
                if !questions.contains(&question) {
                    questions.push(question);
                }
            }
        }
        questions
    }

    /// The usernames `member` has or had, as far as they are known to be theirs: as shown first,
    /// then as the signed list has them.
    pub fn names_of_member<'a>(
        &'a self,
        group: &'a GroupRecord,
        member: &'a GroupMember,
    ) -> Vec<&'a str> {
        let key = member.identity_key.as_str();
        let now = self.handed_on.get(key).map_or(key, String::as_str);
        let mut names = vec![member.username.as_str()];
        names.extend(group.signed_name(key));
        for key in [key, now] {
            let known = self.known_names.get(key).into_iter().flatten().rev();
            names.extend(known.map(String::as_str));
            // Their own word, if nothing says otherwise.
            let said = self.introduced.get(key).map(String::as_str);
            names.extend(said.filter(|said| {
                let other = |k: &str| !self.same_account(key, k) && k != key;
                !self.latest_pair_of(said).is_some_and(other)
            }));
        }
        let mut seen = HashSet::new();
        names.retain(|name| !name.is_empty() && seen.insert(*name));
        names
    }

    /// The usernames the members of `group_id` had before, for the mentions of them in it; ours
    /// (`ours`), or everybody's. Not one that a member has now.
    pub fn former_names_in(&self, group_id: &str, ours: bool) -> Vec<String> {
        let Some(group) = self.groups.get(group_id) else {
            return Vec::new();
        };
        let members = group.members.iter();
        let members = members.filter(|m| !ours || self.is_ours(&m.identity_key));
        let known = |m: &GroupMember| self.known_names.get(&m.identity_key);
        let mut names: Vec<String> = members.filter_map(known).flatten().cloned().collect();
        names.retain(|name| group.members.iter().all(|m| m.username != *name));
        names.sort();
        names.dedup();
        names
    }

    /// Is `key`, which speaks for `member` in `group`, the device `device_id` of their account?
    /// Then the username that leads to it: `claimed`, if that is one of theirs, else the one
    /// they are known by. An account never seen to have linked a device has only the primary one.
    pub fn member_device(
        &self,
        group: &GroupRecord,
        member: &GroupMember,
        claimed: &str,
        key: &str,
        device_id: &str,
    ) -> Option<String> {
        let mut names = self.names_of_member(group, member);
        names.sort_by_key(|name| *name != claimed); // (stable: the others keep their order)
        let mut rosters = names.iter().filter_map(|name| {
            let roster = self.contact_rosters.get(*name)?;
            let theirs = self.same_account(&member.identity_key, &roster.primary_key)
                || listed(roster, &member.identity_key).is_some();
            theirs.then_some((*name, roster))
        });
        let mut any = false;
        let found = rosters.find(|(_, roster)| {
            any = true;
            let mut devices = roster.devices.iter();
            devices.any(|d| d.device_id == device_id && d.identity_key == key)
        });
        if let Some((name, _)) = found {
            // The primary device has the mailbox of each of the account's names.
            let primary = device_id == kt_log::PRIMARY_DEVICE_ID && names[0] == claimed;
            return Some(if primary { claimed } else { name }.to_string());
        }
        let only = !any
            && device_id == kt_log::PRIMARY_DEVICE_ID
            && self.same_account(&member.identity_key, key)
            && self
                .device_owner
                .get(key)
                .is_none_or(|account| account == key);
        only.then(|| names[0].to_string())
    }

    /// What this device calls itself in a call of `group_id`, whose list may still have us under a
    /// username we gave up: that one, as long as it is ours. Members who go by the list alone know
    /// us so, and its mailbox is this device's; not a linked device's, which it never had.
    pub fn my_name_in_group(&self, group_id: &str, username: &str) -> String {
        let group = self.groups.get(group_id);
        let me = group.and_then(|g| g.members.iter().find(|m| self.is_ours(&m.identity_key)));
        let listed = me
            .zip(group)
            .and_then(|(me, g)| g.signed_name(&me.identity_key));
        listed
            .filter(|_| self.self_device_id() == kt_log::PRIMARY_DEVICE_ID)
            .filter(|name| self.previous_usernames.iter().any(|former| former == name))
            .unwrap_or(username)
            .to_string()
    }

    /// The other members of our groups, each by name and key, for word of a change of ours: not
    /// those whose name leads to somebody else by now, nor whom we have blocked.
    pub fn members_to_tell(&self) -> Vec<(String, String)> {
        let mut members = Vec::new();
        for (id, group) in self.groups.iter().filter(|(_, g)| !g.left) {
            for m in &group.members {
                let key = &m.identity_key;
                let blocked = self.contacts.values();
                let mut blocked = blocked.filter(|pin| pin.blocked);
                if !self.is_ours(key)
                    && !self.name_taken(id, &m.username)
                    && !blocked.any(|pin| pin.identity_key == *key)
                {
                    members.push((m.username.clone(), key.clone()));
                }
            }
        }
        members.sort();
        members.dedup();
        members
    }

    /// The admins of groups that still list us under a username we gave up: they are told again
    /// what we go by, once in a while. The first word of it may not have reached them, or found a
    /// device they did not know for ours yet, and nobody else can renew the list.
    pub fn admins_to_tell(&mut self, username: &str, now: u64) -> Vec<(String, String)> {
        if !self.is_primary_device() || now.saturating_sub(self.admins_told_at) < TELL_AGAIN_SECS {
            return Vec::new();
        }
        let mut admins = Vec::new();
        for (id, group) in self.groups.iter().filter(|(_, g)| !g.left) {
            let Some(admin) = &group.admin else {
                continue;
            };
            let mut members = group.members.iter();
            let listed = members.find(|m| self.is_ours(&m.identity_key));
            let listed = listed.and_then(|m| group.signed_name(&m.identity_key));
            if listed.is_none_or(|listed| listed == username) {
                continue;
            }
            let mut members = group.members.iter();
            let admin = members.find(|m| m.identity_key == admin.admin_identity_key);
            if let Some(m) = admin.filter(|m| !self.is_ours(&m.identity_key)) {
                if !self.name_taken(id, &m.username) {
                    admins.push((m.username.clone(), self.key_to_reach(m).to_string()));
                }
            }
        }
        if !admins.is_empty() {
            self.admins_told_at = now;
        }
        admins.sort();
        admins.dedup();
        admins
    }

    /// Is `name` one of those that the holder of `key` (a device of theirs, or their account's)
    /// has or had, and did it, as last looked up, still lead to that device?
    pub fn goes_by_name(&self, key: &str, name: &str) -> bool {
        let account = self.account_of(key).unwrap_or(key);
        let theirs = self.has_had_name(key, name)
            || self.has_had_name(account, name)
            || self.accepted_key(name) == Some(account);
        let leads_there = match self.contact_rosters.get(name) {
            Some(roster) => listed(roster, key).is_some(),
            None => self.name_leads_to(name) == Some(account), // no linked devices
        };
        theirs && leads_there
    }

    /// The name the contact `username` is filed under, whom a call may still know by one they
    /// had before.
    pub fn contact_called(&self, username: &str) -> String {
        if !self.contacts.contains_key(username) {
            let mut known = self.known_names.iter();
            let row = known.find_map(|(key, names)| {
                let had = names.iter().any(|name| name == username);
                had.then(|| self.username_for_peer(key)).flatten()
            });
            if let Some(row) = row {
                return row;
            }
        }
        username.to_string()
    }

    /// The contact `username` is known here by a key their username does not lead to any more:
    /// nothing is sent to the name before the user has accepted the change.
    pub fn key_changed(&self, username: &str) -> bool {
        let (known, now) = (self.accepted_key(username), self.name_leads_to(username));
        known.zip(now).is_some_and(|(known, now)| known != now)
    }

    /// The key to seal for when `member` is meant, whose group may list them by the key of a
    /// device they have unlinked since: then the one their account has now.
    pub fn key_to_reach<'a>(&'a self, member: &'a GroupMember) -> &'a str {
        let listed_key = member.identity_key.as_str();
        let roster = self.contact_rosters.get(&member.username);
        let gone = roster.is_some_and(|r| listed(r, listed_key).is_none());
        let now = self.handed_on.get(listed_key).filter(|_| gone);
        now.map_or(listed_key, String::as_str)
    }

    /// Does a group's list have `device`, or its account, under the name `claimed`? Then that
    /// it calls itself so is no news.
    pub fn listed_so(&self, device: &str, claimed: &str) -> bool {
        let account = self.account_of(device).unwrap_or(device);
        let groups = self.groups.values().filter(|g| !g.left);
        groups.clone().any(|g| {
            let mut keys = [device, account].into_iter();
            keys.any(|key| g.signed_name(key) == Some(claimed))
        })
    }

    /// Nobody could tell whether `change` was by their own hand.
    pub fn note_replacement_unproven(&mut self, change: &KeyChange) {
        self.note_not_handed_on(change);
        for group in self.groups.values_mut() {
            let mut of = group.replaced.iter_mut();
            if let Some(r) = of.find(|r| r.from == change.from && r.to == change.to) {
                r.unproven = true;
            }
        }
    }

    /// The name of whoever has, or had, the key `key` in `group_id`: as the group shows them, or
    /// as they are known here if it does not list them any more.
    pub fn name_in_group(&self, group_id: &str, key: &str) -> Option<String> {
        let group = self.groups.get(group_id)?;
        let shown = |key: &str| {
            let mut members = group.members.iter();
            members
                .find(|m| m.identity_key == key)
                .map(|m| m.username.clone())
        };
        let replaced = || group.replaced.iter().find(|r| r.from == key);
        shown(key)
            .or_else(|| shown(self.handed_on.get(key)?))
            .or_else(|| self.present_name(key).map(str::to_string))
            .or_else(|| self.username_for_peer(key))
            // The name the list had them under; not what whoever is there now goes by.
            .or_else(|| replaced().map(|r| r.username.clone()))
    }
}

impl GroupRecord {
    /// The name the group's signed list has for the member with the key `key`.
    pub(super) fn signed_name(&self, key: &str) -> Option<&str> {
        let of = |m: &&GroupMember| m.identity_key == key;
        let other = self.listed_as.iter().find(of);
        other
            .or_else(|| self.members.iter().find(of))
            .map(|m| &*m.username)
    }

    /// Each member as shown, with the name the signed list has for them.
    pub(super) fn with_signed_names(&self) -> Vec<(GroupMember, String)> {
        let signed = |m: &GroupMember| self.signed_name(&m.identity_key).unwrap_or_default();
        let members = self.members.iter();
        members
            .map(|m| (m.clone(), signed(m).to_string()))
            .collect()
    }

    /// Show the member at `at` as `name`; the signed list has them as `signed`.
    fn show(&mut self, at: usize, name: String, signed: String) {
        let member = &mut self.members[at];
        self.listed_as
            .retain(|l| l.identity_key != member.identity_key);
        if name != signed {
            self.listed_as.push(GroupMember {
                username: signed,
                identity_key: member.identity_key.clone(),
            });
        }
        member.username = name;
    }
}
