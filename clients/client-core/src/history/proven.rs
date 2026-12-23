//! Key pairs that came with a proof.
//!
//! A device's identity key (Curve25519) and signing key (Ed25519) are made together and never
//! change apart. The holder of an identity key can say which signing key goes with it: a
//! signature by the one over the other, which anybody can check. Key transparency hands those
//! out beside its answers, and a resolve passes on the ones that verified
//! ([`ResolvedDevices::proven`](crate::multidevice::ResolvedDevices)).
//!
//! Such a pair is a fact, whoever's name it was found under, so it is kept by key, and it
//! decides before every other rule about whose a device is (`claims`). A pair without a proof
//! is never held against anybody for that: devices of older versions publish none.

use super::*;

/// How many are kept. A contact's, a group member's, ours and any pinned roster's go last.
pub(super) const PROVEN_KEPT: usize = 1024;

impl History {
    /// Remember `pairs` (identity key, signing key), each verified. The first one of a key
    /// stays: only its holder could make another.
    pub fn note_proven(&mut self, pairs: &[(String, String)]) {
        for (key, signer) in pairs {
            if key.is_empty() || signer.is_empty() || self.proven.contains_key(key) {
                continue;
            }
            self.proven.insert(key.clone(), signer.clone());
        }
        self.trim_proven();
    }

    /// The signing key that `key`'s holder vouches for, if it did.
    pub(super) fn proven_signer(&self, key: &str) -> Option<&str> {
        self.proven.get(key).map(String::as_str)
    }

    /// Does what `key`'s holder vouches for contradict that `signer` goes with it?
    pub(super) fn disproved(&self, key: &str, signer: &str) -> bool {
        !signer.is_empty() && self.proven_signer(key).is_some_and(|known| known != signer)
    }

    /// Take over what another device of ours kept.
    pub(super) fn merge_proven(&mut self, other: &History) {
        let pairs: Vec<(String, String)> = other.proven.clone().into_iter().collect();
        self.note_proven(&pairs);
    }

    fn trim_proven(&mut self) {
        if self.proven.len() <= PROVEN_KEPT {
            return;
        }
        let known: HashSet<&str> = self
            .contacts
            .values()
            .map(|pin| pin.identity_key.as_str())
            .chain(
                self.groups
                    .values()
                    .flat_map(|g| g.members.iter().map(|m| m.identity_key.as_str())),
            )
            .chain(
                self.contact_rosters
                    .values()
                    .flat_map(|r| r.devices.iter().map(|d| d.identity_key.as_str())),
            )
            .chain(self.self_primary_key.as_deref())
            .collect();
        let excess = self.proven.len() - PROVEN_KEPT;
        // Strangers' first; if that is not enough, any.
        let mut keys: Vec<(bool, String)> = self
            .proven
            .keys()
            .map(|key| (known.contains(key.as_str()), key.clone()))
            .collect();
        keys.sort();
        for (_, key) in keys.into_iter().take(excess) {
            self.proven.remove(&key);
        }
    }
}
