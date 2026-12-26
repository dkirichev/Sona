//! People known here by a key that their name does not lead to any more.
//!
//! * **It leads to somebody else by now, or nowhere** (`multidevice::members` finds that out):
//!   what we send to a group does not reach that member. Kept with the group, so that its thread
//!   says so once, and so that what is sealed without asking the relay (a ring, "typing") passes
//!   them over too.
//! * **It leads to another key of theirs**: their account's primary role moved to another device,
//!   by a change that the key before it signed ([`History::note_handed_on`]). They stay the
//!   member the group lists, and the contact they were, whichever of their devices writes.

use super::*;

/// Why a member is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhyLeftOut {
    /// Their username belongs to somebody else now.
    NewOwner,
    /// Their username was never bound to the key the group lists: whoever has it is not known
    /// to be that member.
    NotTheirs,
    /// There is no such username at this relay.
    Unknown,
    /// What the relay says of the username cannot be believed.
    Refused,
    /// The relay has no keys for any device of theirs: the account was deleted, or its device was
    /// never set up. They are owed what is said meanwhile. (0.1.74 reads a list with this in it
    /// without the entry.)
    NoKeys,
}

/// A member nothing is sent to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub username: String,
    /// The key the group lists them under.
    pub identity_key: String,
    pub why: WhyLeftOut,
}

impl LeftOut {
    pub fn new(member: &GroupMember, why: WhyLeftOut) -> Self {
        Self {
            username: member.username.clone(),
            identity_key: member.identity_key.clone(),
            why,
        }
    }

    fn is(&self, member: &GroupMember) -> bool {
        self.username == member.username && self.identity_key == member.identity_key
    }

    /// What the group's thread says about it. `admin`: to the group's admin. `ours`: the group
    /// lists us so.
    fn words(&self, admin: bool, ours: bool) -> String {
        let name = &self.username;
        if ours {
            return format!(
                "This group still lists you as “{name}”, a username you gave up. Its messages may \
                 not reach you until its admin removes “{name}” and adds you again under the name \
                 you use now."
            );
        }
        let who = if admin { "You" } else { "The group's admin" };
        match self.why {
            WhyLeftOut::NewOwner => format!(
                "The username “{name}” belongs to somebody else now, so this group's messages no \
                 longer go to it. {who} can remove “{name}” and add them again under the name \
                 they use now."
            ),
            WhyLeftOut::NotTheirs => format!(
                "The username “{name}” does not lead to the person this group lists under it, so \
                 this group's messages do not go to it. {who} can remove “{name}” and add them \
                 again."
            ),
            WhyLeftOut::Unknown => format!(
                "There is no “{name}” on this relay, so this group's messages do not reach them."
            ),
            WhyLeftOut::Refused => format!(
                "What the relay says about “{name}” does not add up, so this group's messages are \
                 not sent to them for now. Everybody else gets them."
            ),
            WhyLeftOut::NoKeys => format!(
                "The relay has no keys for “{name}”: their account may be deleted, or their device \
                 not set up yet. Until it has, this group's messages do not reach them. Everybody \
                 else gets them."
            ),
        }
    }
}

/// A group's member, as something is sent to them. (Equal if it is sent to the same: what is
/// known of the listed key only serves to check an answer.)
#[derive(Debug, Clone)]
pub struct Listed {
    pub member: GroupMember,
    /// The key their account has now, if it is known here that they handed on the one the group
    /// lists.
    pub now: Option<String>,
    /// The signing key that goes with the listed key, if that is known here.
    pub signer: Option<String>,
    /// Their name was seen bound to the listed key: it is an account's, not a linked device's.
    pub bound: bool,
}

impl Listed {
    /// Their name leads to the key `to` now: the question that raises.
    pub(crate) fn moved_to(&self, to: &str) -> KeyChange {
        KeyChange {
            username: self.member.username.clone(),
            from: self.member.identity_key.clone(),
            signer: self.signer.clone(),
            bound: self.bound,
            to: to.to_string(),
        }
    }

    /// A member of whom nothing more is known.
    pub fn only(member: &GroupMember) -> Self {
        Listed {
            member: member.clone(),
            now: None,
            signer: None,
            bound: false,
        }
    }
}

impl PartialEq for Listed {
    fn eq(&self, other: &Self) -> bool {
        self.member == other.member && self.now == other.now
    }
}

impl Eq for Listed {}

/// Somebody is known here by one key, and their name leads to another now: was it they who
/// handed it on? (`Client::handed_on` asks.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub username: String,
    /// The key they are known by here.
    pub from: String,
    /// The signing key that goes with it, if that is known here: who would have signed.
    pub signer: Option<String>,
    /// The name was seen bound to it: it is an account's key, not a linked device's.
    pub bound: bool,
    pub to: String,
}

impl KeyChange {
    pub(super) fn question(&self) -> String {
        format!("key {} to {}", self.from, self.to)
    }
}

impl History {
    /// The account that was known here by the key `from` has the key `to` now, and it was the
    /// holder of `from` who handed it on (`Client::handed_on` found the signatures).
    pub fn note_handed_on(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        // Who had handed theirs on to `from` has `to` now as well.
        for now in self.handed_on.values_mut().filter(|now| *now == from) {
            *now = to.to_string();
        }
        self.handed_on.insert(from.to_string(), to.to_string());
        self.handed_on.retain(|known, now| known != now); // back where it was
        self.carry_in_groups(from, to);
    }

    /// Is `now` the key of the account that is known here by `known`?
    pub(super) fn same_account(&self, known: &str, now: &str) -> bool {
        known == now || self.handed_on.get(known).is_some_and(|to| to == now)
    }

    /// The key a contact is known by here, if their account has the key `account` now and they
    /// handed it on themselves. (That it changed is still for the user to accept before anything
    /// is sent: what a contact writes stays in their conversation meanwhile.)
    pub(super) fn contact_known_by(&self, account: &str) -> Option<&str> {
        if self.handed_on.is_empty() {
            return None;
        }
        self.contacts
            .iter()
            .find(|(name, pin)| {
                pin.request.is_none()
                    && pin.identity_key != account
                    && self.same_account(&pin.identity_key, account)
                    && self.name_leads_to(name) == Some(account)
            })
            .map(|(_, pin)| pin.identity_key.as_str())
    }

    /// The user accepted that a contact known by `from` has the key `to` now. If they handed it
    /// on themselves, their conversation goes on under it.
    pub fn carry_conversation(&mut self, from: &str, to: &str) {
        if from == to || !self.same_account(from, to) {
            return;
        }
        self.settings_move(from, to);
        let Some(before) = self.conversations.remove(from) else {
            return;
        };
        self.join_conversation(to, before);
        self.owed_moves(from, to);
        self.changes_move(from, to);
        self.forwards_move(from, to);
        self.outbox_moves(from, to);
    }

    /// `more` is part of the conversation with `peer`.
    pub(super) fn join_conversation(&mut self, peer: &str, more: Conversation) {
        let into = self.conversations.entry(peer.to_string()).or_default();
        let here = std::mem::take(&mut into.messages);
        into.messages = order::join_threads(here, more.messages);
        into.disappearing_secs = into.disappearing_secs.or(more.disappearing_secs);
    }

    /// The key the conversation with `peer` is kept under here. Another device of ours names it
    /// by the key it knows them by: it may have accepted a change that is not accepted here yet,
    /// or the other way round.
    pub(super) fn thread_of(&self, peer: &str) -> String {
        let filed = |key: &str| self.contacts.values().any(|p| p.identity_key == key);
        if self.handed_on.is_empty() || filed(peer) {
            return peer.to_string();
        }
        let here = self.contact_known_by(peer);
        let since = self.handed_on.get(peer).map(String::as_str);
        here.or(since.filter(|key| filed(key)))
            .unwrap_or(peer)
            .to_string()
    }

    /// `device` writes as the contact `claimed`, whose name leads to another key now than they are
    /// known by here, and it is that account's: whether they handed it on is to be asked before
    /// what it sent is judged. It waits until that is answered.
    pub fn key_to_ask_about(&self, device: &str, claimed: &str) -> Option<String> {
        let change = self.parted_contact(claimed)?;
        let theirs = device == change.to || self.account_of(device) == Some(change.to.as_str());
        (theirs && !self.asked_lately(&change.question())).then(|| claimed.to_string())
    }

    /// They did not hand it on, as far as anybody can tell: not asked again for a while.
    pub fn note_not_handed_on(&mut self, change: &KeyChange) {
        self.ask_once(&change.question());
    }

    /// An accepted contact's name that was last resolved to another key than the contact is
    /// known by here, with both keys: whether they handed it on themselves is worth asking
    /// (`Client::handed_on`), unless that is known.
    pub fn parted_contact(&self, username: &str) -> Option<KeyChange> {
        let known = self.accepted_key(username)?;
        let now = self.name_leads_to(username)?;
        self.key_change(username, known, now)
    }

    /// `username`, known here by the key `from`, has the key `to` now: the question that raises,
    /// unless it is answered.
    pub fn key_change(&self, username: &str, from: &str, to: &str) -> Option<KeyChange> {
        (!self.same_account(from, to)).then(|| KeyChange {
            username: username.to_string(),
            from: from.to_string(),
            signer: self.signer_known(username, from).map(str::to_string),
            bound: self.was_bound(username, from),
            to: to.to_string(),
        })
    }

    pub(super) fn accepted_key(&self, username: &str) -> Option<&str> {
        let pin = self.contacts.get(username)?;
        pin.request.is_none().then_some(pin.identity_key.as_str())
    }

    /// The identity key `username` was bound to when it was last resolved here.
    pub(crate) fn name_leads_to(&self, username: &str) -> Option<&str> {
        self.latest_pair_of(username)
    }

    /// `member`, with what is known here of the key they have now.
    pub fn listed(&self, member: &GroupMember) -> Listed {
        let (name, key) = (&member.username, &member.identity_key);
        Listed {
            member: member.clone(),
            now: self.handed_on.get(key).cloned(),
            signer: self.signer_known(name, key).map(str::to_string),
            bound: self.was_bound(name, key),
        }
    }

    /// Is `member` of a group our own account, `my_username` by now? The key says so: a group
    /// goes on listing whoever changed their username under the one they were added with, and
    /// ours may have been somebody else's when they were added. The name decides only while
    /// nobody is known by that key.
    pub fn is_me(&self, member: &GroupMember, my_username: &str) -> bool {
        let key = member.identity_key.as_str();
        self.is_ours(key) || (member.username == my_username && !self.is_somebodys(key))
    }

    /// Is `key` our account's, one it had before its primary role moved, or that of another
    /// device of ours?
    pub fn is_ours(&self, key: &str) -> bool {
        let me = self.self_primary_key.as_deref();
        me.is_some_and(|me| self.same_account(key, me)) || self.is_own_device(key)
    }

    /// Those of the keys `group_id`'s messages were sent under that are ours.
    pub fn our_keys_in(&self, group_id: &str) -> HashSet<&str> {
        let messages = self.groups.get(group_id).map(|g| g.messages.iter());
        let senders = messages.into_iter().flatten();
        let mut keys: HashSet<&str> = senders.filter_map(|m| m.sender.as_deref()).collect();
        keys.retain(|key| self.is_ours(key));
        keys
    }

    pub(super) fn has_our_key(&self, member: &GroupMember) -> bool {
        self.is_ours(&member.identity_key)
    }

    /// Is somebody other than us known here by `key`?
    fn is_somebodys(&self, key: &str) -> bool {
        self.self_primary_key.is_some()
            && (self.contacts.values().any(|pin| pin.identity_key == key)
                || self.introduced.contains_key(key)
                || self.known_names.contains_key(key))
    }

    /// Does one of `members` have our key?
    pub(super) fn lists_us(&self, members: &[GroupMember]) -> bool {
        // (By the key we have now, as nearly always: asked for every group at every message.)
        let me = self.self_primary_key.as_deref();
        members.iter().any(|m| me == Some(m.identity_key.as_str()))
            || members.iter().any(|m| self.is_ours(&m.identity_key))
    }

    /// `member` under the name they go by now, for something sent to them. (A group shows them
    /// under the one before while a call of theirs runs, and a list may still have it.)
    pub(super) fn listed_now(&self, member: &GroupMember) -> Listed {
        let key = &member.identity_key;
        let now = self.present_name(key);
        let now = now.filter(|_| self.has_had_name(key, &member.username));
        self.listed(&GroupMember {
            username: now.unwrap_or(&member.username).to_string(),
            identity_key: key.clone(),
        })
    }

    /// The members of `group_id`, for a message to them, under the names they go by now: not
    /// ourselves, as far as our key says which of them that is.
    pub fn members_listed(&self, group_id: &str) -> Vec<Listed> {
        let members = self.groups.get(group_id).map(|g| g.members.as_slice());
        let others = members.unwrap_or_default().iter();
        others
            .filter(|m| !self.is_ours(&m.identity_key))
            .map(|m| self.listed_now(m))
            .collect()
    }

    /// The members of `group_id` whose name, when last resolved here, was bound to another key
    /// than the group lists: each with that key.
    pub fn parted_members(&self, group_id: &str) -> Vec<(Listed, String)> {
        let members = self.groups.get(group_id).map(|g| g.members.as_slice());
        members
            .unwrap_or_default()
            .iter()
            .filter(|m| !self.is_ours(&m.identity_key))
            .filter_map(|m| {
                let now = self.name_leads_to(&m.username)?;
                (!self.same_account(&m.identity_key, now))
                    .then(|| (self.listed(m), now.to_string()))
            })
            .collect()
    }

    /// Something was sent to `group_id`, or made ready for it: these members were left out, and
    /// these reached. Says so in the thread where it is news. Returns whether it was.
    /// (Reached is whoever has devices. Whether those have keys: [`Self::note_without_keys`].)
    pub fn note_left_out(
        &mut self,
        group_id: &str,
        left_out: &[LeftOut],
        reached: &[GroupMember],
        at: u64,
    ) -> bool {
        let there = |l: &LeftOut| l.why != WhyLeftOut::NoKeys && reached.iter().any(|m| l.is(m));
        self.note(group_id, left_out, there, at)
    }

    /// The relay has said for long enough that it has no keys for these members of `group_id`;
    /// those `with` keys can be sent to. As [`note_left_out`](Self::note_left_out).
    pub(crate) fn note_without_keys(
        &mut self,
        group_id: &str,
        without: &[GroupMember],
        with: &[GroupMember],
        at: u64,
    ) -> bool {
        let without = without.iter();
        let without: Vec<LeftOut> = without
            .map(|m| LeftOut::new(m, WhyLeftOut::NoKeys))
            .collect();
        let there = |l: &LeftOut| l.why == WhyLeftOut::NoKeys && with.iter().any(|m| l.is(m));
        self.note(group_id, &without, there, at)
    }

    fn note(
        &mut self,
        group_id: &str,
        left_out: &[LeftOut],
        reached: impl Fn(&LeftOut) -> bool,
        at: u64,
    ) -> bool {
        let me = self.self_primary_key.clone().unwrap_or_default();
        let admin = self.is_group_admin(&me, group_id);
        let Some(group) = self.groups.get_mut(group_id) else {
            return false;
        };
        if left_out.is_empty() && group.left_out.is_empty() {
            return false;
        }
        let members = &group.members;
        group
            .left_out
            .retain(|l| members.iter().any(|m| l.is(m)) && !reached(l));
        let mut news = Vec::new();
        for l in left_out {
            if group.members.iter().any(|m| l.is(m)) && !group.left_out.contains(l) {
                group
                    .left_out
                    .retain(|old| old.username != l.username || old.identity_key != l.identity_key);
                group.left_out.push(l.clone());
                news.push(l.words(admin, l.identity_key == me));
            }
        }
        for words in &news {
            self.record_group_system(group_id, words, at);
        }
        !news.is_empty()
    }

    /// Was `username`, as `group_id` lists it, found not to be that member's? For what is
    /// sealed without asking the relay: a ring, "typing".
    pub fn name_taken(&self, group_id: &str, username: &str) -> bool {
        self.groups.get(group_id).is_some_and(|g| {
            let taken = |l: &&LeftOut| {
                matches!(l.why, WhyLeftOut::NewOwner | WhyLeftOut::NotTheirs)
                    && l.username == username
            };
            let listed = |l: &LeftOut| g.members.iter().any(|m| l.is(m));
            g.left_out.iter().filter(taken).any(listed)
        })
    }
}
