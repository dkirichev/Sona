//! Whose a mailbox is.
//!
//! The directory names the keys of each mailbox by its hash, and there are two kinds of hash.
//! An account's is that of its username, and the Key Transparency log says whose the name is.
//! A linked device's mailbox and a device's call mailbox have hashes **derived** from the
//! account's and the device's id: they belong to the account they are derived from and are
//! nobody's name.
//!
//! So a binding is taken only for a hash that is not derived from an account or a device in the
//! log, and only if the keys the mailbox is held with are the name's ([`may_bind`]). A device
//! gets the mailbox derived for it whatever is there ([`give`]). A relay that starts puts the
//! directory in order by the same rules ([`settle`]); the log itself is never changed.

use std::collections::{BTreeSet, HashSet};

use kt_log::{KtEntry, KtLog, KtRecord, KtRosterEntry, PRIMARY_DEVICE_ID};
use protocol_types::{call_mailbox_hash, device_mailbox_hash, IdentityHash};

use crate::state::{DirectoryEntry, Inner};

/// Is `hash` spelled the one way hashes are: 64 lowercase hex characters? Everything is kept
/// under the text of a hash, so another spelling would be another key for the same one.
pub fn well_spelled(hash: &str) -> bool {
    IdentityHash::from_hex(hash).is_some_and(|h| h.as_str() == hash)
}

/// The mailboxes derived from the accounts and devices in the log.
#[derive(Default)]
pub struct Derived(HashSet<[u8; 32]>);

impl Derived {
    pub fn of(kt: &KtLog) -> Self {
        let mut derived = Self::default();
        for record in (0..kt.size()).filter_map(|i| kt.record(i)) {
            match record {
                KtRecord::Binding(entry) => derived.account(&entry.username_hash),
                KtRecord::Roster(roster) => derived.devices(roster),
            }
        }
        derived
    }

    /// `account` is in the log now.
    pub fn account(&mut self, account: &str) {
        self.device(account, PRIMARY_DEVICE_ID);
    }

    /// The devices of `roster` are.
    pub fn devices(&mut self, roster: &KtRosterEntry) {
        for d in &roster.devices {
            self.device(&roster.username_hash, &d.device_id);
        }
    }

    fn device(&mut self, account: &str, id: &str) {
        if !well_spelled(account) {
            return;
        }
        // (The primary's own mailbox is the account's, which is a name's.)
        let own = (id != PRIMARY_DEVICE_ID).then(|| device_mailbox_hash(account, id));
        let both = [own.flatten(), call_mailbox_hash(account, id)];
        self.0
            .extend(both.iter().flatten().filter_map(|h| bytes(h.as_str())));
    }

    pub fn contains(&self, hash: &str) -> bool {
        bytes(hash).is_some_and(|hash| self.0.contains(&hash))
    }
}

fn bytes(hash: &str) -> Option<[u8; 32]> {
    hex::decode(hash).ok()?.try_into().ok()
}

/// May `entry` bind its hash, as far as the mailbox goes? Not if the mailbox is a device's, nor
/// if it is held with keys that are neither the name's by the log nor those `entry` is signed
/// with. Whoever has the name's keys by the log may always bind it: the directory can be behind.
/// (Whether the log takes the entry is the log's to say.)
pub fn may_bind(inner: &Inner, entry: &KtEntry) -> bool {
    let hash = &entry.username_hash;
    if inner.derived.contains(hash) {
        return false;
    }
    let Some(held) = inner.directory.get(hash) else {
        return true;
    };
    let signer = entry.prev_signing_key.as_ref();
    let bound = inner.kt.latest_index_for(hash);
    let bound = bound.and_then(|index| inner.kt.entry(index));
    let signer = signer.unwrap_or(&entry.signing_key);
    held.signing_key == *signer
        || bound.is_some_and(|bound| [&held.signing_key, signer].contains(&&bound.signing_key))
}

/// `mailbox` is derived for the device with `signing_key`, in `roster` if it is its own and not
/// its call mailbox. If it is held as a name, with other keys, all that goes with those is
/// dropped: the record, the push address, the call key, the open sockets. The messages in it are
/// the device's and stay.
pub fn give(inner: &mut Inner, mailbox: &str, signing_key: &str, roster: Option<&KtRosterEntry>) {
    let held = inner.directory.get(mailbox);
    if held.is_some_and(|held| held.signing_key == signing_key)
        || inner.kt.latest_index_for(mailbox).is_none()
    {
        return;
    }
    clear(inner, mailbox);
    if !call_key_is_of(inner, mailbox, roster) {
        drop_call_key(inner, mailbox);
    }
}

/// Is the call key under `mailbox` one that a device of `roster` signed? (Also if there is none.)
fn call_key_is_of(inner: &Inner, mailbox: &str, roster: Option<&KtRosterEntry>) -> bool {
    let binding = inner.call_keys.get(mailbox);
    binding.is_none_or(|b| roster.is_some_and(|r| b.verify(&r.username_hash, r)))
}

fn drop_call_key(inner: &mut Inner, mailbox: &str) {
    inner.call_keys.remove(mailbox);
    if let Some(db) = &inner.db {
        let _ = db.delete_call_key(mailbox);
    }
}

fn clear(inner: &mut Inner, mailbox: &str) {
    inner.directory.remove(mailbox);
    inner.push.remove(mailbox);
    inner.live.remove(mailbox);
    if let Some(db) = &inner.db {
        let _ = db.delete_directory(mailbox);
        let _ = db.delete_push(mailbox);
    }
}

fn put(inner: &mut Inner, mailbox: &str, identity_key: &str, signing_key: &str) {
    let entry = DirectoryEntry {
        identity_key: identity_key.to_owned(),
        signing_key: signing_key.to_owned(),
        // (The device hands in new ones when it sees that there are none.)
        one_time_keys: Default::default(),
        fallback_key: None,
    };
    if let Some(db) = &inner.db {
        let _ = db.upsert_directory(mailbox, &entry);
    }
    inner.directory.insert(mailbox.to_owned(), entry);
}

/// Put the directory in order, once everything is loaded: every device in the list of an account
/// that is here holds the mailboxes derived for it. How many had to be put right.
pub fn settle(inner: &mut Inner) -> usize {
    let mut accounts = BTreeSet::new();
    for record in (0..inner.kt.size()).filter_map(|i| inner.kt.record(i)) {
        if let KtRecord::Binding(entry) = record {
            if well_spelled(&entry.username_hash) {
                accounts.insert(entry.username_hash.clone());
            }
        }
    }
    accounts.iter().map(|a| settle_account(inner, a)).sum()
}

fn settle_account(inner: &mut Inner, account: &str) -> usize {
    let index = inner.kt.latest_index_for(account);
    let Some(bound) = index.and_then(|i| inner.kt.entry(i)).cloned() else {
        return 0;
    };
    let held = inner.directory.get(account);
    let here = held.is_some_and(|held| held.signing_key == bound.signing_key);
    // (A list from before the name changed hands says nothing about its devices now.)
    let is_its = |r: &&KtRosterEntry| {
        r.devices.iter().any(|d| {
            d.device_id == PRIMARY_DEVICE_ID
                && d.identity_key == bound.identity_key
                && d.signing_key == bound.signing_key
        })
    };
    let roster = inner.kt.latest_roster_for(account).filter(is_its).cloned();
    let mut changed = 0;
    for d in roster.iter().flat_map(|r| &r.devices) {
        let own = device_mailbox_hash(account, &d.device_id);
        let own = own.filter(|_| d.device_id != PRIMARY_DEVICE_ID);
        let Some((own, call)) = own.zip(call_mailbox_hash(account, &d.device_id)) else {
            continue;
        };
        let own = own.as_str();
        let keys = here.then(|| (d.identity_key.clone(), d.signing_key.clone()));
        changed += usize::from(settle_mailbox(inner, own, keys, false));
        let foreign = !call_key_is_of(inner, own, roster.as_ref());
        if foreign {
            drop_call_key(inner, own);
        }
        let keys = call_keys(inner, own).filter(|_| here);
        changed += usize::from(settle_mailbox(inner, call.as_str(), keys, foreign));
    }
    // The primary's own mailbox is the account's, and its call key was taken from nobody else.
    if let Some(call) = call_mailbox_hash(account, PRIMARY_DEVICE_ID) {
        let keys = call_keys(inner, account).filter(|_| here);
        changed += usize::from(settle_mailbox(inner, call.as_str(), keys, false));
    }
    changed
}

/// The keys (identity and signing) of the call mailbox that goes with `mailbox`.
fn call_keys(inner: &Inner, mailbox: &str) -> Option<(String, String)> {
    let binding = inner.call_keys.get(mailbox)?;
    Some((binding.call_key.clone(), binding.call_signing_key.clone()))
}

/// `mailbox` belongs to whoever has `keys` (identity and signing). Without any, a record there is
/// `foreign`, or not. Whether it had to be changed.
fn settle_mailbox(
    inner: &mut Inner,
    mailbox: &str,
    keys: Option<(String, String)>,
    foreign: bool,
) -> bool {
    let held = inner.directory.get(mailbox).map(|held| &held.signing_key);
    let foreign = foreign || inner.kt.latest_index_for(mailbox).is_some();
    let right = match (held, &keys) {
        (Some(held), Some((_, signing_key))) => held == signing_key,
        (None, Some(_)) => false,
        (Some(_), None) => !foreign,
        (None, None) => true,
    };
    if right {
        return false;
    }
    clear(inner, mailbox);
    if let Some((identity_key, signing_key)) = keys {
        put(inner, mailbox, &identity_key, &signing_key);
    }
    true
}
