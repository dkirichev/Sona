//! A name on its way from one key to another: following it afterwards, and who may send it.

use super::{KtLog, KtRecord};
use crate::entry::KtEntry;
use crate::keyproof::canonical_b64;
use crate::roster::{KtRosterEntry, PRIMARY_DEVICE_ID};

/// The longest chain served, in bindings. A name is bound anew when its owner's primary device
/// moves, and when it is given up or taken: a few times in the life of a name.
pub const MAX_KEY_CHAIN: usize = 64;

/// How a name got from an identity key to where it is now ([`KtLog::chain_from`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyPath {
    /// The bindings of the name since, in order, up to the one in force: from the last one to
    /// that key, or, for a key that was only ever a linked device's, from the one in force when
    /// `listed_by`, the first roster with it, was published.
    Bindings {
        entries: Vec<KtEntry>,
        listed_by: Option<KtRosterEntry>,
    },
    /// The key was this name's, more than [`MAX_KEY_CHAIN`] bindings ago.
    TooLong,
    /// The key was never this name's, nor a linked device's under it.
    Never,
}

impl KtLog {
    /// How `username_hash` got from an identity key (with the signing key that is its own) to
    /// where it is now.
    pub fn chain_from(&self, username_hash: &str, identity: &[u8; 32]) -> KeyPath {
        let Some(signing) = self.pairs.signing_of(identity) else {
            return KeyPath::Never;
        };
        let (identity, signing) = (crate::b64e(identity), crate::b64e(signing));
        let bindings = self.by_user.get(username_hash).map_or(&[][..], |v| v);
        let bound = bindings.iter().rposition(|&index| {
            self.binding_at(index)
                .is_some_and(|e| e.identity_key == identity && e.signing_key == signing)
        });
        let (start, listed_by) = match bound {
            Some(start) => (start, None),
            // The first roster with it, not the last: that is the account the device joined.
            None => match self.first_roster_with(username_hash, &identity, &signing) {
                Some((index, roster)) => {
                    let before = bindings.partition_point(|&binding| binding < index);
                    (before.saturating_sub(1), Some(roster.clone()))
                }
                None => return KeyPath::Never,
            },
        };
        let since = &bindings[start..];
        if since.len() > MAX_KEY_CHAIN {
            return KeyPath::TooLong;
        }
        KeyPath::Bindings {
            entries: since
                .iter()
                .filter_map(|&index| self.binding_at(index).cloned())
                .collect(),
            listed_by,
        }
    }

    fn first_roster_with(
        &self,
        username_hash: &str,
        identity: &str,
        signing: &str,
    ) -> Option<(usize, &KtRosterEntry)> {
        let rosters = self.rosters_by_user.get(username_hash)?;
        rosters
            .iter()
            .find_map(|&index| match &self.records[index] {
                KtRecord::Roster(roster) => roster
                    .devices
                    .iter()
                    .any(|d| d.identity_key == identity && d.signing_key == signing)
                    .then_some((index, roster)),
                KtRecord::Binding(_) => None,
            })
    }

    /// Do the keys `entry` binds the name to agree to it, as far as the log can tell? A binding
    /// signed with the signing key it names says so itself. One signed by the key before it
    /// hands the name to another device, and that device must be the account's: listed, under
    /// its own signature, in the roster of the binding in force. (Keys the log has never seen
    /// are nobody else's.)
    pub fn keys_agree(&self, entry: &KtEntry) -> bool {
        let handed_on = entry
            .prev_signing_key
            .as_ref()
            .is_some_and(|prev| *prev != entry.signing_key);
        let known = canonical_b64(&entry.identity_key)
            .is_some_and(|identity| self.pairs.signing_of(&identity).is_some());
        if !handed_on || !known {
            return true;
        }
        let current = self
            .latest_index_for(&entry.username_hash)
            .and_then(|index| self.binding_at(index));
        let roster = self.latest_roster_for(&entry.username_hash);
        let (Some(current), Some(roster)) = (current, roster) else {
            return false;
        };
        // A roster is taken only from the holder of the binding in force, so one whose primary
        // is that binding's is its holder's.
        let is_current = roster.devices.iter().any(|d| {
            d.device_id == PRIMARY_DEVICE_ID
                && d.identity_key == current.identity_key
                && d.signing_key == current.signing_key
        });
        is_current
            && roster
                .devices
                .iter()
                .any(|d| d.identity_key == entry.identity_key && d.signing_key == entry.signing_key)
    }
}
