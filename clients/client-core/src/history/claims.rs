//! Whose a device is.
//!
//! A device has two keys that are made together and never change apart: the Curve25519 identity
//! key its sessions are known by, and the Ed25519 signing key that signs what it publishes. **A
//! key belongs to the device whose signing key it vouches for.** So a verified binding or roster
//! speaks for exactly those identity keys that go with its signing keys, and a device is
//! attributed to an account ([`History::account_of`]) only if the roster that lists it does:
//!
//! 1. **What the key's holder vouches for decides** (`proven`): a pair that contradicts it is not
//!    believed, whatever stands behind it, and one that agrees with it needs nothing else.
//! 2. **Our own keys are known**: whoever names our account's key with another signing key does
//!    not speak for us, and a device of ours is nobody else's.
//! 3. Between two names that pair one key differently, neither with a proof (devices of older
//!    versions publish none), the one with the better [`Standing`] here is believed: the name
//!    the device gives itself over its own ratchet session, then the contact pinned under that
//!    key. Of two equal claims to an *account's* key, neither attributes another device to it; a
//!    *linked* device stays where it is. A contact pinned under a key counts also while the
//!    signing key that belongs to it is not known here ([`History::names_to_settle`], `names`).
//!
//! What a name was bound to before counts more than what it publishes now: a name can have a new
//! owner, a pair of keys cannot.
//!
//! **In a group** the members' list says whose key is whose, and only for that group
//! ([`History::member_speaking`]): a device speaks for a member if it is the member's key, or
//! if the roster published under the member's own name lists it beside that key. What other
//! names publish, and what other groups list, makes no difference there.
//!
//! What is withheld is attribution only. The roster is still pinned (its anti-rollback rule
//! is untouched) and still says where messages *to that name* go; a device whose claim is not
//! believed is treated as the unknown device it is. One case is refused outright
//! ([`PinRefused::OtherSigner`]): a **name** whose account key comes with a signing key it is known
//! not to go with. Nothing is sent to it.
//!
//! A pair that nothing here contradicts is believed.

use super::*;
use crate::multidevice::ResolvedDevices;

/// Why what the relay served for a name was not taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PinRefused {
    #[error(transparent)]
    Rollback(#[from] RosterRollback),
    #[error(
        "the keys published for “{username}” do not belong together — the username may have been \
         given up and taken over"
    )]
    OtherSigner { username: String },
}

impl From<PinRefused> for crate::ClientError {
    fn from(refused: PinRefused) -> Self {
        match refused {
            PinRefused::Rollback(rollback) => rollback.into(),
            PinRefused::OtherSigner { .. } => crate::ClientError::OtherSigner(refused.to_string()),
        }
    }
}

/// Key pairs kept per name: the one it is bound to and those before it (a primary transfer, a
/// new owner). One whose key somebody is known under here is kept beyond that.
pub(super) const PAIRS_KEPT: usize = 4;

/// An account's key pair, as key transparency bound it to a username.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BoundKeys {
    pub(super) identity_key: String,
    signing_key: String,
}

/// How well a name's claim to a key is supported here, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    /// Its own binding or roster says so, and nothing else.
    Published,
    /// The same, and the name is an accepted contact's (counted for an account's key only: a
    /// contact whose primary device changed).
    Contact,
    /// An accepted contact of that name is pinned under this key.
    Pinned,
    /// The key's holder gave this name, over its own session.
    Introduced,
}

/// What a claim is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    /// The account's own key: what its other devices are attributed to.
    Account,
    /// One of its devices.
    Device,
}

/// The device `key` in `roster`.
pub(super) fn listed<'a>(roster: &'a RosterPin, key: &str) -> Option<&'a RosterDevice> {
    roster.devices.iter().find(|d| d.identity_key == key)
}

/// The signing key of the account `account` in `devices`: its primary record's. Empty if
/// there is none, or on a pin written before signing keys were kept.
fn account_signer<'a>(devices: &'a [RosterDevice], account: &str) -> &'a str {
    let primary = |d: &&RosterDevice| d.device_id == kt_log::PRIMARY_DEVICE_ID;
    let theirs = || devices.iter().filter(|d| d.identity_key == account);
    theirs()
        .find(primary)
        .or_else(|| theirs().next())
        .map_or("", |d| d.signing_key.as_str())
}

/// The signing key `roster` pairs `key` with; empty if unknown.
pub(super) fn signer_in<'a>(roster: &'a RosterPin, key: &str) -> &'a str {
    if key == roster.primary_key {
        return account_signer(&roster.devices, key);
    }
    listed(roster, key).map_or("", |d| d.signing_key.as_str())
}

/// The key pair `resolved` found the account bound to (the signing key may be unknown).
pub(super) fn bound_pair(resolved: &ResolvedDevices) -> (&str, &str) {
    let account = &resolved.primary_key;
    (account, account_signer(&resolved.devices, account))
}

/// Put `pair` before `pairs`, which are newer, unless its identity key has one there.
fn keep_older(pairs: &mut Vec<BoundKeys>, pair: &BoundKeys) {
    if pairs.iter().all(|b| b.identity_key != pair.identity_key) {
        pairs.insert(0, pair.clone());
    }
}

fn differ(one: &str, other: &str) -> bool {
    !one.is_empty() && !other.is_empty() && one != other
}

impl History {
    /// The account (its primary identity key) `device` is attributed to: a pinned roster
    /// lists it, and that roster is believed both about its own account key and about this
    /// device (see the module docs).
    pub(super) fn account_of(&self, device: &str) -> Option<&str> {
        let Some(account) = self.device_owner.get(device) else {
            return self.contact_known_by(device); // an account with this one device
        };
        if let Some(contact) = self.contact_known_by(account) {
            // Their account's key changed by their own hand: they are the contact they were.
            return self.lists(account, device).then_some(contact);
        }
        if account == device {
            return Some(account); // its own account: nothing is attributed to anybody else
        }
        self.lists(account, device).then_some(account.as_str())
    }

    /// Does a pinned roster of `account` that is believed about it list `device`?
    fn lists(&self, account: &str, device: &str) -> bool {
        self.contact_rosters
            .iter()
            .filter(|(_, roster)| roster.primary_key == account)
            .any(|(name, roster)| self.speaks_for(name, roster, device))
    }

    /// Is `name`'s `roster` believed that `device` is one of its account's?
    fn speaks_for(&self, name: &str, roster: &RosterPin, device: &str) -> bool {
        let account = roster.primary_key.as_str();
        let Some(d) = listed(roster, device) else {
            return false;
        };
        if self.own_signer(device).is_some() && self.self_primary_key.as_deref() != Some(account) {
            return false; // a device of ours
        }
        self.believed(name, account, signer_in(roster, account), Role::Account)
            && self.believed(name, device, &d.signing_key, Role::Device)
    }

    /// Is `name`, which pairs `key` with `signer`, believed about it?
    pub(super) fn believed(&self, name: &str, key: &str, signer: &str, role: Role) -> bool {
        if let Some(own) = self.own_signer(key) {
            return !differ(own, signer);
        }
        // What the key's holder vouches for decides, whatever stands behind the claim. (That a
        // device is one of an account's is more than its pair: see `disputed_by`.)
        if self.disproved(key, signer) {
            return false;
        }
        let vouched = self.proven_signer(key) == Some(signer);
        if vouched && role == Role::Account {
            return true;
        }
        (vouched || !self.paired_otherwise(name, key, signer))
            && self.disputed_by(name, key, signer, role).next().is_none()
    }

    /// The names whose claim to `key` stands in the way of `name`'s, which pairs it with
    /// `signer`.
    pub(super) fn disputed_by<'a>(
        &'a self,
        name: &'a str,
        key: &'a str,
        signer: &'a str,
        role: Role,
    ) -> impl Iterator<Item = &'a str> {
        let mine = self.standing(name, key, role);
        self.names_of(key)
            .filter(move |other| *other != name)
            .filter(move |other| {
                let theirs = self.signer_of(other, key).unwrap_or("");
                if self.disproved(key, theirs) {
                    return false;
                }
                if differ(theirs, signer) {
                    return true;
                }
                // Not known to be another account's. A contact pinned under the key counts
                // all the same: against an account's key until the pairs are known to be
                // one, and against a listing as somebody's *device* always (it is an
                // account of its own).
                let same = !theirs.is_empty() && !signer.is_empty();
                self.pinned_under(other, key)
                    && !(role == Role::Account && (same || self.is_listed_by(other, name)))
            })
            .filter(move |other| {
                let theirs = self.standing(other, key, role);
                theirs > mine || (theirs == mine && role == Role::Account)
            })
    }

    /// The signing key that belongs to `key`, if it is our account's or one of our own
    /// devices'; empty while ours is not known yet.
    pub(super) fn own_signer(&self, key: &str) -> Option<&str> {
        let me = self.self_primary_key.as_deref()?;
        if key == me {
            return Some(self.self_signing_key.as_deref().unwrap_or(""));
        }
        let mine = self.self_signing_key.as_deref()?;
        self.contact_rosters
            .values()
            .filter(|roster| roster.primary_key == me && signer_in(roster, me) == mine)
            .find_map(|roster| listed(roster, key))
            .map(|d| d.signing_key.as_str())
    }

    /// Every name that key transparency was seen to pair with `key`, or that a contact is
    /// pinned under it with.
    fn names_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        let rows = self
            .contacts
            .iter()
            .filter(move |(name, _)| self.pinned_under(name, key))
            .map(|(name, _)| name.as_str());
        let rosters = self
            .contact_rosters
            .iter()
            .filter(move |(_, roster)| listed(roster, key).is_some())
            .map(|(name, _)| name.as_str());
        let bound = self
            .bound_keys
            .iter()
            .filter(move |(_, pairs)| pairs.iter().any(|b| b.identity_key == key))
            .map(|(name, _)| name.as_str());
        rows.chain(rosters).chain(bound)
    }

    /// Is the key pair `other` is bound to a device of `name`'s roster, by that device's own
    /// signature? Then the two are one account: its primary role moved to that device, which
    /// then changed the username.
    fn is_listed_by(&self, other: &str, name: &str) -> bool {
        let (Some(pairs), Some(roster)) =
            (self.bound_keys.get(other), self.contact_rosters.get(name))
        else {
            return false;
        };
        roster.devices.iter().any(|d| {
            pairs
                .iter()
                .any(|b| b.identity_key == d.identity_key && b.signing_key == d.signing_key)
        })
    }

    /// Is `name` an accepted contact pinned under `key`? (Not a stranger blocked without ever
    /// having been accepted: that row has the key for a name.)
    fn pinned_under(&self, name: &str, key: &str) -> bool {
        self.contacts.get(name).is_some_and(|pin| {
            pin.request.is_none() && pin.identity_key == key && !(pin.blocked && name == key)
        })
    }

    fn standing(&self, name: &str, key: &str, role: Role) -> Standing {
        if self.introduced.get(key).is_some_and(|said| said == name) {
            return Standing::Introduced;
        }
        if self.pinned_under(name, key) {
            return Standing::Pinned;
        }
        let contact = self.contacts.get(name).is_some_and(|p| p.request.is_none());
        if contact && role == Role::Account {
            return Standing::Contact;
        }
        Standing::Published
    }

    /// The signing key `name` paired `key` with, if known: the pair it was bound to, else what
    /// its pinned roster says. In this order: a name can have a new owner, and what it was
    /// bound to before is about the old one's key.
    pub(super) fn signer_of(&self, name: &str, key: &str) -> Option<&str> {
        self.bound_keys
            .get(name)
            .and_then(|pairs| pairs.iter().find(|bound| bound.identity_key == key))
            .map(|bound| bound.signing_key.as_str())
            .or_else(|| {
                self.contact_rosters
                    .get(name)
                    .map(|roster| signer_in(roster, key))
                    .filter(|signer| !signer.is_empty())
            })
    }

    /// The signing key that goes with `key`, as its holder vouches or as `name` was bound to it.
    pub(super) fn signer_known(&self, name: &str, key: &str) -> Option<&str> {
        self.proven_signer(key)
            .or_else(|| self.signer_of(name, key))
            .filter(|signer| !signer.is_empty())
    }

    /// Does `signer` go with `key`? By its holder's proof, or by what any name was bound to:
    /// `None` if nothing is known of it.
    pub(super) fn pair_known(&self, key: &str, signer: &str) -> Option<bool> {
        if let Some(proven) = self.proven_signer(key) {
            return Some(proven == signer);
        }
        let known = |name| self.signer_of(name, key).filter(|known| !known.is_empty());
        let mut known = self.names_of(key).filter_map(known).peekable();
        known.peek()?;
        Some(known.all(|known| known == signer))
    }

    /// Was `name` seen bound to `key`?
    pub(super) fn was_bound(&self, name: &str, key: &str) -> bool {
        let mut pairs = self.bound_keys.get(name).into_iter().flatten();
        pairs.any(|b| b.identity_key == key)
    }

    /// Did `name` pair `key` with a different signing key before?
    fn paired_otherwise(&self, name: &str, key: &str, signer: &str) -> bool {
        self.signer_of(name, key)
            .is_some_and(|known| differ(known, signer))
    }

    /// The member of `group` that `device` speaks for there: it is the member's own key, or
    /// the verified roster of the member's own name lists it as a device of that key — or a
    /// roster under another name of the same account does (a member renamed since): one that
    /// pairs the key as the member's name did or, while nothing is known of that, the name the
    /// key's holder gave us, or a contact's on that key. (Not against what is known: their last
    /// word may be a name they have given up since.) See the module docs.
    pub fn member_speaking<'a>(
        &self,
        group: &'a GroupRecord,
        device: &str,
    ) -> Option<&'a GroupMember> {
        let under = |key: &str| group.members.iter().find(|m| m.identity_key == key);
        if self.is_own_device(device) || self.self_primary_key.as_deref() == Some(device) {
            // Or the list has this very device, or the one that was our primary then: the role
            // moved since it was made.
            return under(self.self_primary_key.as_deref()?)
                .or_else(|| under(device))
                .or_else(|| group.members.iter().find(|m| self.is_ours(&m.identity_key)));
        }
        if let Some(member) = under(device) {
            return Some(member);
        }
        let others = || {
            let members = group.members.iter();
            members.filter(|m| self.own_signer(&m.identity_key).is_none())
        };
        match self.members_listing(group, device).as_slice() {
            [] => {}
            [one] => return Some(one),
            // Two members publish it. The name it gives itself, else where it is already.
            many => {
                let said = self.introduced.get(device);
                let owner = self.device_owner.get(device);
                return many
                    .iter()
                    .find(|m| said == Some(&m.username))
                    .or_else(|| many.iter().find(|m| owner == Some(&m.identity_key)))
                    .copied();
            }
        }
        let account = self.account_of(device)?;
        // (Or the key the group lists was handed on to it, under that other name.)
        let moved = |m: &&GroupMember| {
            m.identity_key != account && self.same_account(&m.identity_key, account)
        };
        others().find(|m| {
            moved(m)
                || m.identity_key == account
                    && self.contact_rosters.iter().any(|(name, roster)| {
                        roster.primary_key == account
                            && listed(roster, device).is_some()
                            && match self
                                .proven_signer(account)
                                .or_else(|| self.signer_of(&m.username, account))
                            {
                                Some(signer) => signer == signer_in(roster, account),
                                None => {
                                    self.introduced.get(account) == Some(name)
                                        || self.pinned_under(name, account)
                                }
                            }
                    })
        })
    }

    /// The members of `group` whose own name's roster lists `device`, as far as that roster is
    /// believed: it is the account's that the group lists, by its key or by the one that key's
    /// holder handed it on to.
    fn members_listing<'a>(&self, group: &'a GroupRecord, device: &str) -> Vec<&'a GroupMember> {
        let lists = |m: &&GroupMember| {
            self.own_signer(&m.identity_key).is_none()
                && self.contact_rosters.get(&m.username).is_some_and(|roster| {
                    let account = roster.primary_key.as_str();
                    let signer = signer_in(roster, account);
                    self.same_account(&m.identity_key, account)
                        && listed(roster, device)
                            .is_some_and(|d| !self.disproved(device, &d.signing_key))
                        && match self.proven_signer(account) {
                            Some(proven) => !differ(proven, signer),
                            None => {
                                !self.paired_otherwise(&m.username, account, signer)
                                    && !self.goes_by_another(account, &m.username, signer)
                            }
                        }
                })
        };
        group.members.iter().filter(lists).collect()
    }

    /// Do two members of `group` publish `device`, and it did not say whose it is?
    pub(super) fn contested(&self, group: &GroupRecord, device: &str) -> bool {
        if self.is_own_device(device) || group.members.iter().any(|m| m.identity_key == device) {
            return false;
        }
        let listing = self.members_listing(group, device);
        let said = self.introduced.get(device);
        listing.len() > 1 && listing.iter().all(|m| said != Some(&m.username))
    }

    /// Does the holder of `key` go by another name than `name` (their own word), one that key
    /// transparency pairs the key with another signing key for than `signer`?
    fn goes_by_another(&self, key: &str, name: &str, signer: &str) -> bool {
        self.introduced
            .get(key)
            .filter(|said| *said != name)
            .and_then(|said| self.signer_of(said, key))
            .is_some_and(|theirs| differ(theirs, signer))
    }

    /// The key `device` sends under in this group: ours for a device of ours, that of the
    /// member it speaks for ([`member_speaking`](Self::member_speaking)), else its own — which
    /// the group does not list.
    pub(super) fn group_sender(&self, group_id: &str, device: &str) -> String {
        if self.is_own_device(device) {
            if let Some(me) = &self.self_primary_key {
                return me.clone();
            }
        }
        self.groups
            .get(group_id)
            .and_then(|group| self.member_speaking(group, device))
            .map_or(device, |member| &member.identity_key)
            .to_string()
    }

    /// Refuse a verified resolve of `username` that pairs the identity key this name had
    /// before with another signing key (see the module docs).
    pub(crate) fn check_signer(
        &self,
        username: &str,
        resolved: &ResolvedDevices,
    ) -> Result<(), PinRefused> {
        let (key, signer) = bound_pair(resolved);
        let another = match self.proven_signer(key) {
            Some(proven) => differ(proven, signer),
            None => self.paired_otherwise(username, key, signer),
        };
        if another {
            return Err(PinRefused::OtherSigner {
                username: username.to_string(),
            });
        }
        Ok(())
    }

    /// Remember the key pair a verified resolve found `username` bound to.
    pub(crate) fn remember_bound_keys(&mut self, username: &str, resolved: &ResolvedDevices) {
        let (key, signer) = bound_pair(resolved);
        if signer.is_empty() {
            return;
        }
        let bound = BoundKeys {
            identity_key: key.to_string(),
            signing_key: signer.to_string(),
        };
        let mut pairs = self.bound_keys.remove(username).unwrap_or_default();
        pairs.retain(|b| *b != bound && !self.disproved(&b.identity_key, &b.signing_key));
        pairs.push(bound);
        // The oldest goes, but not the pair of a contact's or a member's key: it is what tells
        // that key's owner from whoever has the name now.
        while pairs.len() > PAIRS_KEPT {
            let known = |key: &str| {
                let mut members = self.groups.values().flat_map(|g| g.members.iter());
                members.any(|m| m.identity_key == key)
                    || self.contacts.values().any(|pin| pin.identity_key == key)
            };
            let last = pairs.len() - 1;
            let Some(at) = pairs[..last].iter().position(|b| !known(&b.identity_key)) else {
                break;
            };
            pairs.remove(at);
        }
        self.bound_keys.insert(username.to_string(), pairs);
    }

    /// The identity key of the pair `username` was bound to when last resolved.
    pub(super) fn latest_pair_of(&self, username: &str) -> Option<&str> {
        let pair = self.bound_keys.get(username)?.last()?;
        Some(&pair.identity_key)
    }

    /// Keep the account pair of each pinned roster whose name has none for that key here: the
    /// next roster of the name replaces this one,
    /// and by then the name may be somebody else's. Only where the name is known here under
    /// that key, as a contact or a group's member: any other says nothing about anybody here.
    /// Done whenever a history is opened.
    pub(super) fn keep_pinned_pairs(&mut self) {
        for (name, roster) in &self.contact_rosters {
            let account = roster.primary_key.as_str();
            let signer = signer_in(roster, account);
            let mut members = self.groups.values().flat_map(|g| g.members.iter());
            let known = self.pinned_under(name, account)
                || members.any(|m| m.username == *name && m.identity_key == account);
            if known && !signer.is_empty() {
                let pair = BoundKeys {
                    identity_key: account.to_string(),
                    signing_key: signer.to_string(),
                };
                keep_older(self.bound_keys.entry(name.clone()).or_default(), &pair);
            }
        }
    }

    /// Take over the key pairs another device of ours kept, behind those known here.
    pub(super) fn merge_bound_keys(&mut self, other: &History) {
        for (name, pairs) in &other.bound_keys {
            let mine = self.bound_keys.entry(name.clone()).or_default();
            pairs.iter().rev().for_each(|pair| keep_older(mine, pair));
        }
    }

    /// Put `devices`, just verified as `username`'s, on the attribution map — except one that
    /// another account's roster already has there and `username` has no better claim to.
    pub(super) fn map_devices(&mut self, username: &str, account: &str, devices: &[RosterDevice]) {
        for d in devices {
            if !self.stays_elsewhere(username, account, devices, d) {
                self.device_owner
                    .insert(d.identity_key.clone(), account.to_string());
            }
        }
    }

    /// Is `d`, which `username` (of `account`) lists, attributed to another account that has
    /// at least as good a claim to it?
    fn stays_elsewhere(
        &self,
        username: &str,
        account: &str,
        devices: &[RosterDevice],
        d: &RosterDevice,
    ) -> bool {
        let key = d.identity_key.as_str();
        let Some(now) = self.device_owner.get(key).filter(|now| *now != account) else {
            return false;
        };
        let signer = account_signer(devices, account);
        let me = self.self_primary_key.as_deref();
        if me == Some(account) && self.self_signing_key.as_deref() == Some(signer) {
            return false; // our own roster says which devices are ours
        }
        if self.own_signer(key).is_some() {
            let ours = |(name, r): (&String, &RosterPin)| name != username && r.primary_key == *now;
            return me == Some(now) && self.contact_rosters.iter().any(ours);
        }
        if self.disproved(key, &d.signing_key) {
            return true;
        }
        let mine = self.standing(username, key, Role::Device);
        let we_are_believed = self.believed(username, account, signer, Role::Account);
        self.contact_rosters
            .iter()
            .filter(|(name, roster)| *name != username && &roster.primary_key == now)
            .filter_map(|(name, roster)| Some((name, roster, listed(roster, key)?)))
            .filter(|(_, _, theirs)| !self.disproved(key, &theirs.signing_key))
            .any(|(name, roster, theirs)| {
                let standing = self.standing(name, key, Role::Device);
                let same = !d.signing_key.is_empty() && theirs.signing_key == d.signing_key;
                // Vouched for by the device itself in both: the later roster, as ever, unless
                // the other name is better known for it.
                let better = standing > mine || (standing == mine && !same);
                // One that is not believed about its own account holds nothing against one
                // that is.
                let signer = signer_in(roster, now);
                better && (!we_are_believed || self.believed(name, now, signer, Role::Account))
            })
    }

    /// Take `gone` (devices of `username`'s previous roster, of `account`) off the attribution
    /// map — not one that is there for another account, or that another account's roster,
    /// pairing it with another signing key, lists.
    pub(super) fn unmap_devices(&mut self, username: &str, account: &str, gone: &[RosterDevice]) {
        for d in gone {
            let key = d.identity_key.as_str();
            let others = self.contact_rosters.iter().any(|(name, roster)| {
                name != username
                    && roster.primary_key == account
                    && differ(signer_in(roster, key), &d.signing_key)
            });
            if !others && self.device_owner.get(key).is_some_and(|a| a == account) {
                self.device_owner.remove(key);
            }
        }
    }

    /// The pinned roster of the contact `username`, if it is theirs: it names the key they were
    /// accepted under. A name that has a new owner is resolved like any other, and the pin is
    /// the new owner's — who is not the contact until the user accepts the changed key.
    pub fn contact_roster(&self, username: &str) -> Option<&RosterPin> {
        let key = self.contacts.get(username)?.identity_key.as_str();
        self.contact_rosters.get(username).filter(|roster| {
            (roster.primary_key == key || listed(roster, key).is_some())
                && !self.paired_otherwise(username, key, signer_in(roster, key))
        })
    }

    /// Is the roster pinned under `username` the contact's of that name, if there is one? (Any
    /// other name's is whoever's it is.)
    pub(crate) fn roster_is_contacts(&self, username: &str) -> bool {
        self.accepted_key(username).is_none()
            || self.pinned_roster(username).is_none()
            || self.contact_roster(username).is_some()
    }

    /// The accepted contacts, other than `username`, pinned under `key`.
    pub fn contacts_sharing(&self, username: &str, key: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .contacts
            .keys()
            .filter(|name| *name != username && self.pinned_under(name, key))
            .cloned()
            .collect();
        names.sort();
        names
    }

    /// The contact whose key `username` is published with, if it does not go with both: key
    /// transparency pairs it with one signing key for the contact and with another for
    /// `username`, and its holder did not introduce itself as `username`.
    pub fn borrowed_key(&self, username: &str, key: &str) -> Option<String> {
        let signer = self.signer_of(username, key)?;
        let vouched = self.proven_signer(key) == Some(signer);
        if vouched || self.introduced.get(key).is_some_and(|n| n == username) {
            return None;
        }
        self.contacts_sharing(username, key)
            .into_iter()
            .find(|other| self.signer_of(other, key).is_some_and(|s| s != signer))
    }

    /// Our account's key pair, as a verified resolve of our own name found it.
    pub fn adopt_self(&mut self, me: &ResolvedDevices) {
        let (key, signer) = bound_pair(me);
        self.set_self_keys(key, signer);
    }

    /// Our account's primary key pair (`signing_key` empty: not known). With it our own roster
    /// is told from any other, and its devices are ours, wherever another put them before.
    pub fn set_self_keys(&mut self, identity_key: &str, signing_key: &str) {
        let before = self.self_primary_key.clone();
        self.set_self_primary_key(identity_key);
        if signing_key.is_empty() {
            return;
        }
        // The role moved to another device of ours: a group may go on listing us by the key of
        // the one that had it.
        if let Some(before) = before.filter(|before| before != identity_key) {
            self.note_handed_on(&before, identity_key);
        }
        self.self_signing_key = Some(signing_key.to_string());
        let ours: Vec<String> = self
            .contact_rosters
            .values()
            .filter(|r| r.primary_key == identity_key)
            .filter(|r| signer_in(r, identity_key) == signing_key)
            .flat_map(|r| r.devices.iter().map(|d| d.identity_key.clone()))
            .filter(|device| {
                self.device_owner
                    .get(device)
                    .is_none_or(|a| a != identity_key)
            })
            .collect();
        for device in ours {
            self.device_owner.insert(device, identity_key.to_string());
        }
        self.stay_where_listed();
    }

    /// This device's own key pair, at unlock. On the primary it is the account's. A linked
    /// device learns the account's from its own account's roster — the one that lists this
    /// device with the key only this device signs with.
    pub fn know_this_device(&mut self, identity_key: &str, signing_key: &str) {
        self.this_device = Some(identity_key.to_string());
        if self.is_primary_device() {
            self.set_self_keys(identity_key, signing_key);
            return;
        }
        let Some(me) = self.self_primary_key.clone() else {
            return;
        };
        if self.self_signing_key.is_some() {
            return;
        }
        let signer = self
            .contact_rosters
            .values()
            .filter(|r| r.primary_key == me && signer_in(r, identity_key) == signing_key)
            .map(|r| signer_in(r, &me).to_string())
            .find(|signer| !signer.is_empty());
        self.self_signing_key = signer;
    }
}
