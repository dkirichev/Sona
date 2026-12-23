//! Which signing key goes with which identity key, over everything in the log.
//!
//! A device's two long-term keys are made together and never change apart, whatever happens to
//! the names and rosters they appear under. So the log can say for every identity key in it
//! which signing key is its own: the first it appeared with — a key is nobody else's to publish
//! before its owner does — or the one its holder vouches for with a [`KeyProof`], which
//! settles it for good.
//!
//! [`KtLog`](crate::KtLog) keeps this index as records are appended; it is not what decides
//! whether a record may be. That is for the caller that takes records in ([`KeyPairs::check`]),
//! before it appends: replaying a log that is already public must accept every record in it.

use std::collections::{HashMap, HashSet};

use crate::entry::KtEntry;
use crate::keyproof::{
    canonical_b64, identity_key_bytes, signing_key_bytes, KeyProof, VerifiedKeyProof,
};
use crate::roster::{KtRosterEntry, MAX_DEVICES};

/// An identity key and a signing key named together, as bytes.
pub type KeyPair = ([u8; 32], [u8; 32]);

/// Why the keys a new record names are not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeysRefused {
    #[error("malformed key")]
    Malformed,
    #[error("a key is listed twice")]
    Twice,
    #[error("this key is registered to another account")]
    Taken,
}

/// The keys a binding names, if a device can have such keys (see [`identity_key_bytes`]).
pub fn keys_of_binding(entry: &KtEntry) -> Result<KeyPair, KeysRefused> {
    key_pair(&entry.identity_key, &entry.signing_key)
}

/// The keys a roster names, every device with two of its own.
///
/// Devices past [`MAX_DEVICES`] are not looked at: the log refuses such a roster itself.
pub fn keys_of_roster(roster: &KtRosterEntry) -> Result<Vec<KeyPair>, KeysRefused> {
    let mut pairs: Vec<KeyPair> = Vec::new();
    for device in roster.devices.iter().take(MAX_DEVICES) {
        let (identity, signing) = key_pair(&device.identity_key, &device.signing_key)?;
        if pairs.iter().any(|(i, s)| *i == identity || *s == signing) {
            return Err(KeysRefused::Twice);
        }
        pairs.push((identity, signing));
    }
    Ok(pairs)
}

fn key_pair(identity_key: &str, signing_key: &str) -> Result<KeyPair, KeysRefused> {
    identity_key_bytes(identity_key)
        .zip(signing_key_bytes(signing_key))
        .ok_or(KeysRefused::Malformed)
}

/// What came of a key proof ([`KeyPairs::hold`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofOutcome {
    /// It is held now, and was not before.
    Stored,
    /// One for the same pair was held already; that one stays.
    Held,
    /// The identity key is not in the log. Nothing is kept for it.
    Unknown,
    /// The key's holder has already vouched for another signing key. That stays.
    Settled,
}

/// Numbers for the operator: no names, no keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PairStats {
    /// Identity keys in the log.
    pub keys: usize,
    /// Of those, with a key proof.
    pub proven: usize,
    /// Pairs in the log other than an identity key and its own signing key.
    pub contradicting: usize,
    /// Records naming a key that is not 32 bytes in canonical base64 (not in the index).
    pub unreadable: usize,
}

struct Own {
    signing: [u8; 32],
    proof: Option<KeyProof>,
}

/// The index. One entry per identity key in the log, so it grows with the log and never on its
/// own.
#[derive(Default)]
pub struct KeyPairs {
    by_identity: HashMap<[u8; 32], Own>,
    contradicting: HashSet<KeyPair>,
    unreadable: usize,
}

impl KeyPairs {
    /// A record naming these keys joined the log. Only decodes: this runs for every record of a
    /// replay, and under the caller's lock.
    pub(crate) fn note(&mut self, identity_key: &str, signing_key: &str) {
        let (Some(identity), Some(signing)) =
            (canonical_b64(identity_key), canonical_b64(signing_key))
        else {
            self.unreadable += 1;
            return;
        };
        let own = self.by_identity.entry(identity).or_insert(Own {
            signing,
            proof: None,
        });
        if own.signing != signing {
            self.contradicting.insert((identity, signing));
        }
    }

    /// May a new record name `pairs`? Each identity key must be new to the log or named with
    /// its own signing key. The exception is a key nobody has vouched for yet: its holder is
    /// taken at their word over whoever came first, if the record comes with the `proofs` of
    /// it.
    pub fn check(&self, pairs: &[KeyPair], proofs: &[VerifiedKeyProof]) -> Result<(), KeysRefused> {
        let fits = |(identity, signing): &KeyPair| match self.by_identity.get(identity) {
            None => true,
            Some(own) if own.signing == *signing => true,
            Some(own) => {
                own.proof.is_none()
                    && proofs
                        .iter()
                        .any(|p| p.identity() == identity && p.signing() == signing)
            }
        };
        match pairs.iter().all(fits) {
            true => Ok(()),
            false => Err(KeysRefused::Taken),
        }
    }

    /// Keep `proof` if its identity key is in the log. The first one for a key settles which
    /// signing key is its own.
    pub fn hold(&mut self, proof: &VerifiedKeyProof) -> ProofOutcome {
        let (identity, signing) = (*proof.identity(), *proof.signing());
        let Some(own) = self.by_identity.get_mut(&identity) else {
            return ProofOutcome::Unknown;
        };
        match (own.signing == signing, own.proof.is_some()) {
            (true, true) => return ProofOutcome::Held,
            (false, true) => return ProofOutcome::Settled,
            (true, false) => {}
            (false, false) => {
                self.contradicting.insert((identity, own.signing));
                self.contradicting.remove(&(identity, signing));
                own.signing = signing;
            }
        }
        own.proof = Some(proof.proof().clone());
        ProofOutcome::Stored
    }

    /// The proofs held for these identity keys (base64), each key once.
    pub fn proofs_for<'a>(
        &self,
        identity_keys: impl IntoIterator<Item = &'a str>,
    ) -> Vec<KeyProof> {
        let mut proofs: Vec<KeyProof> = Vec::new();
        for key in identity_keys {
            let held = canonical_b64(key).and_then(|key| self.by_identity.get(&key));
            if let Some(proof) = held.and_then(|own| own.proof.as_ref()) {
                if proofs.iter().all(|p| p.identity_key != proof.identity_key) {
                    proofs.push(proof.clone());
                }
            }
        }
        proofs
    }

    /// The signing key that goes with an identity key in the log.
    pub fn signing_of(&self, identity: &[u8; 32]) -> Option<&[u8; 32]> {
        self.by_identity.get(identity).map(|own| &own.signing)
    }

    pub fn stats(&self) -> PairStats {
        PairStats {
            keys: self.by_identity.len(),
            proven: self
                .by_identity
                .values()
                .filter(|own| own.proof.is_some())
                .count(),
            contradicting: self.contradicting.len(),
            unreadable: self.unreadable,
        }
    }
}
