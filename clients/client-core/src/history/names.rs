//! What accounts call themselves, and which names are looked up for it: a contact is filed under
//! the name they go by once key transparency says it is theirs.

use std::time::Instant;

use super::claims::{bound_pair, listed, signer_in, Role};
use super::*;
use crate::multidevice::ResolvedDevices;

/// Most names one round of questions asks for.
const SETTLE_AT_ONCE: usize = 8;

fn not_ours(device: &str) -> String {
    format!("ours {device}")
}

impl History {
    /// `device` gave the name `claimed` over its own ratchet session. Kept for a key a roster,
    /// a contact or a group knows (the only ones a claim can be disputed for).
    pub fn note_introduction(&mut self, device: &str, claimed: &str) {
        if claimed.is_empty() || self.introduced.get(device).is_some_and(|n| n == claimed) {
            return;
        }
        let known = self.device_owner.contains_key(device)
            || self.contacts.values().any(|p| p.identity_key == device)
            || self
                .groups
                .values()
                .any(|g| g.members.iter().any(|m| m.identity_key == device));
        if !known {
            return;
        }
        self.introduced
            .insert(device.to_string(), claimed.to_string());
        // The account it named lists it too: that is where it belongs.
        if let Some(roster) = self.contact_rosters.get(claimed) {
            if self.own_signer(device).is_none() && listed(roster, device).is_some() {
                let account = roster.primary_key.clone();
                self.device_owner.insert(device.to_string(), account);
            }
        }
    }

    /// `device`, which some roster lists, calls itself `claimed`, and nothing here connects
    /// that name with it or its account: a contact renamed since, or a device that goes with
    /// another account. Key transparency knows; what it sent waits for that. Asked once
    /// in [`KT_BINDING_TTL`] for a device, whatever names it gives. (Only of one attributed to
    /// an account: another is held as any unknown device is.)
    pub fn name_to_check(&mut self, device: &str, claimed: &str) -> Option<String> {
        let account = self.account_of(device)?;
        let theirs = |key: &str| key == device || key == account;
        let connected = claimed.is_empty()
            || self.own_signer(device).is_some()
            || self.has_had_name(device, claimed)
            || self.listed_so(device, claimed)
            || self
                .contact_rosters
                .get(claimed)
                .is_some_and(|r| theirs(&r.primary_key) || listed(r, device).is_some())
            || self
                .bound_keys
                .get(claimed)
                .is_some_and(|pairs| pairs.iter().any(|b| theirs(&b.identity_key)))
            || self.contacts.iter().any(|(row, pin)| match &pin.request {
                Some(request) => request.claimed == claimed && theirs(&pin.identity_key),
                None => row == claimed && theirs(&pin.identity_key),
            });
        let once = format!("device {device}");
        (!connected && self.ask_once(&once)).then(|| claimed.to_string())
    }

    /// `device` sends what only our own other devices send ([`InboundEvent::is_own_copy`]) and is
    /// nobody's here: it may have been linked since our own roster was last looked at. Not one
    /// that a look found not to be ours, for [`KT_BINDING_TTL`]; and not on the primary device,
    /// which links them all itself.
    pub fn may_be_ours(&self, device: &str) -> bool {
        !self.is_primary_device()
            && self.account_of(device).is_none()
            && !self.contacts.values().any(|p| p.identity_key == device)
            && !self.asked_lately(&not_ours(device))
    }

    /// Our own roster, looked at just now, does not list `device`.
    pub fn note_not_ours(&mut self, device: &str) {
        self.ask_once(&not_ours(device));
    }

    pub(super) fn asked_lately(&self, what: &str) -> bool {
        self.settle_asked
            .get(what)
            .is_some_and(|at| at.elapsed() < KT_BINDING_TTL)
    }

    /// Has `what` not been asked for in the last [`KT_BINDING_TTL`]? From now on it has.
    pub(super) fn ask_once(&mut self, what: &str) -> bool {
        self.settle_asked
            .retain(|_, at| at.elapsed() < KT_BINDING_TTL);
        if self.settle_asked.contains_key(what) {
            return false;
        }
        self.settle_asked.insert(what.to_string(), Instant::now());
        true
    }

    /// Is a pinned roster of `username` not believed about its account's key, so that its
    /// other devices are attributed to nobody? (For the diagnostic, and tests.)
    pub fn roster_disputed(&self, username: &str) -> bool {
        self.contact_rosters.get(username).is_some_and(|roster| {
            let account = roster.primary_key.as_str();
            !self.believed(username, account, signer_in(roster, account), Role::Account)
        })
    }

    /// Is `device` on `username`'s pinned roster, and does it turn on a name never looked up
    /// whether that roster is believed? What it sends waits for that rather than being taken
    /// for a stranger's. (Not what another device under that name sends: one of a new owner of
    /// the name, whose predecessor's roster is still the pinned one, has nothing to wait for —
    /// [`names_to_settle`](Self::names_to_settle) would never ask on its behalf.)
    pub fn device_unsettled(&self, username: &str, device: &str) -> bool {
        self.contact_rosters.get(username).is_some_and(|roster| {
            let account = roster.primary_key.as_str();
            listed(roster, device).is_some()
                && self.own_signer(account).is_none()
                && self.proven_signer(account).is_none()
                && self
                    .disputed_by(username, account, signer_in(roster, account), Role::Account)
                    .any(|other| self.never_looked_up(other, account))
        })
    }

    /// Is nothing known here of what key transparency pairs `key` with for `name`, nor of whom
    /// the name is bound to?
    fn never_looked_up(&self, name: &str, key: &str) -> bool {
        self.signer_of(name, key).is_none() && !self.bound_keys.contains_key(name)
    }

    /// Names to ask key transparency about: they were never looked up here, and only that
    /// keeps the devices of a pinned roster from being attributed (a contact renamed since, or not
    /// resolved for long). None, as a rule. A name is given once in [`KT_BINDING_TTL`]. (A
    /// group's members are looked at together: `held`.)
    pub fn names_to_settle(&mut self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for (name, roster) in &self.contact_rosters {
            let account = roster.primary_key.as_str();
            if roster.devices.len() < 2 || self.own_signer(account).is_some() {
                continue; // attributes no other device, or ours
            }
            if self.proven_signer(account).is_some() {
                continue; // nothing turns on a name
            }
            let signer = signer_in(roster, account);
            names.extend(
                self.disputed_by(name, account, signer, Role::Account)
                    .filter(|other| self.never_looked_up(other, account))
                    .map(str::to_string),
            );
        }
        names.sort();
        names.dedup();
        self.asked_now(names)
    }

    /// Names to look up because a contact goes by them now, by their own word, or a member of a
    /// group does (`known_names`): the contact is filed, and the member shown, under a new name
    /// only once key transparency says it is theirs ([`remember_name`](Self::remember_name)
    /// takes the answer). A name is given once in [`KT_BINDING_TTL`].
    pub fn names_to_remember(&mut self) -> Vec<String> {
        let mut names: Vec<String> = self
            .introduced
            .iter()
            .filter(|(_, said)| !self.contacts.contains_key(*said))
            .filter(|(device, _)| {
                let row = self.contact_of(device);
                row.is_some_and(|pin| !pin.blocked) && self.own_signer(device).is_none()
            })
            .map(|(_, said)| said.clone())
            .collect();
        names.extend(self.member_names_to_look_up());
        names.sort();
        names.dedup();
        self.asked_now(names)
    }

    /// Does a contact say they go by `name` now? (Not whether it is theirs.)
    pub(super) fn contact_says(&self, name: &str) -> bool {
        self.introduced
            .iter()
            .any(|(device, said)| said == name && self.contact_of(device).is_some())
    }

    /// The accepted contact that `device` is, or is a device of.
    fn contact_of(&self, device: &str) -> Option<&ContactPin> {
        let accepted = |key: &str| {
            let mut rows = self.contacts.values();
            rows.find(|pin| pin.identity_key == key && pin.request.is_none())
        };
        accepted(device).or_else(|| accepted(self.account_of(device)?))
    }

    /// Key transparency said `resolved` of `name`, which a contact or a group's member goes by
    /// now: if the name is bound to the key of the device that said so, or of its account, the
    /// pair is kept, the contact filed under it and the member shown so. Nothing else is taken
    /// from it: no roster is pinned, nobody's devices change hands. Whether it is somebody's here.
    pub fn remember_name(&mut self, name: &str, resolved: &ResolvedDevices) -> bool {
        self.note_proven(&resolved.proven);
        let (key, _) = bound_pair(resolved);
        let theirs = self.goes_by(name, key).is_some();
        if (!theirs && self.members_called(name, resolved).is_empty())
            || self.check_signer(name, resolved).is_err()
        {
            self.note_name_given_up(name, Some(&resolved.primary_key));
            return false;
        }
        self.remember_bound_keys(name, resolved);
        // (Asked again with the pair known: a device that a contact's roster lists with another
        // signing key than its own is not the contact's.)
        let contact = self.goes_by(name, key);
        let members = self.members_called(name, resolved);
        for listed in &members {
            self.note_present_name(listed, key, name);
        }
        let Some(contact) = contact else {
            return !members.is_empty();
        };
        self.take_name(&contact, key, name) || !members.is_empty()
    }

    /// The key of the contact who said they go by `name` now, on the device `key` or one of its
    /// account.
    fn goes_by(&self, name: &str, key: &str) -> Option<String> {
        self.introduced.iter().find_map(|(device, said)| {
            let theirs = said == name && (device == key || self.account_of(device) == Some(key));
            let pin = theirs.then(|| self.contact_of(device)).flatten()?;
            Some(pin.identity_key.clone())
        })
    }

    /// File the contact known by `contact` under `name`, which is bound to `key`: theirs, or that
    /// of a device of theirs, which is the account now.
    pub(super) fn take_name(&mut self, contact: &str, key: &str, name: &str) -> bool {
        self.note_present_name(contact, key, name);
        // What their devices called themselves until now is no news any more.
        let theirs = |device: &str| {
            [device, self.account_of(device).unwrap_or(device)]
                .iter()
                .any(|k| *k == contact || *k == key)
        };
        let before: Vec<String> = self
            .introduced
            .iter()
            .filter(|(device, said)| *said != name && theirs(device))
            .map(|(device, _)| device.clone())
            .collect();
        for device in before {
            self.introduced.remove(&device);
        }
        self.rename_contact(contact, name)
    }

    /// Is `name` known here to be bound to `key`?
    pub(super) fn name_bound_to(&self, name: &str, key: &str) -> bool {
        self.latest_pair_of(name) == Some(key) || self.kt_bound(key, name)
    }

    /// Those of `names` that are to be asked for now: a few, and none asked for lately.
    fn asked_now(&mut self, names: Vec<String>) -> Vec<String> {
        let mut asked = Vec::new();
        for name in names {
            if asked.len() < SETTLE_AT_ONCE && self.ask_once(&name) {
                asked.push(name);
            }
        }
        asked
    }

    /// The answer about `names` did not come: they may be asked for again at once.
    pub fn ask_again(&mut self, names: &[String]) {
        self.settle_asked.retain(|asked, _| !names.contains(asked));
    }
}
