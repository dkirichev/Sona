//! Key proofs over the wire: handing ours over, taking others' in, and following a name from
//! one key to another.
//!
//! A [`KeyProof`] shows that the holder of an identity key vouches for a signing key
//! ([`kt_log::keyproof`]). The relay serves the ones it holds beside every binding and roster;
//! they are checked here and handed on as [`ProvenPair`]s. An older relay serves none, and an
//! account that has not been opened with a version that makes one has none: a missing proof
//! says nothing about a key.

use crate::*;

/// An identity key and the signing key its holder vouches for, as (identity, signing): shown
/// by a key proof that was checked.
pub type ProvenPair = (String, String);

/// What the relay's log says of how a name got from one key to another
/// ([`Client::fetch_key_chain`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChain {
    /// The way from that key to the one the name is bound to now.
    Bindings(KeyHistory),
    /// The key was never this name's: no binding of it names the key, and no roster lists it as
    /// a linked device. Whoever has the name is not known to be its holder.
    NeverBound,
    /// The relay does not offer this (an older one).
    Unsupported,
}

/// Bindings of one name, verified: each entry's signature, one following the other without a
/// gap, the last one in force now (proved to be in the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHistory {
    /// From the last binding to the key asked about, up to the one in force; for a linked
    /// device's key, from the binding it was linked under. Never empty.
    pub entries: Vec<KtEntry>,
    /// The signing key that the key asked about goes with there: in that binding, or in the
    /// roster that lists it. For who knows it to compare.
    pub from_signer: String,
    /// Checked key proofs for the keys in them.
    pub proven: Vec<ProvenPair>,
}

impl KeyHistory {
    /// The binding in force now.
    pub fn latest(&self) -> &KtEntry {
        self.entries.last().expect("never empty")
    }

    /// Did every change since come with the signature of the key before it — so that whoever
    /// held the key asked about handed the name on themselves (their primary device moved)?
    /// `false` if somebody new claimed the name on the way.
    pub fn same_owner(&self) -> bool {
        self.entries[1..]
            .iter()
            .all(|entry| entry.prev_signing_key.is_some())
    }
}

/// What came of handing a device's own key proof to the relay
/// ([`Client::publish_key_proof`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyProofState {
    /// The relay has it, and serves it with every binding and roster that names the key.
    Held,
    /// The relay does not know this key, or has it settled otherwise: nothing it would serve.
    NotTaken,
    /// It is an older relay, which has no use for one.
    Unsupported,
}

/// The pairs shown by those of `served` that hold, for the identity keys in `named` (what the
/// answer they came with is about). At most one per key, whatever a relay sends.
pub(crate) fn proven_pairs<'a>(
    served: &[KeyProof],
    named: impl IntoIterator<Item = &'a str>,
) -> Vec<ProvenPair> {
    let mut proven: Vec<ProvenPair> = Vec::new();
    for key in named {
        if proven.iter().any(|(identity, _)| identity == key) {
            continue;
        }
        let shown = served.iter().find(|p| p.identity_key == key);
        if let Some(proof) = shown.filter(|p| p.verify().is_some()) {
            proven.push((proof.identity_key.clone(), proof.signing_key.clone()));
        }
    }
    proven
}

/// This device's own proof, to go with something it publishes. Without one the relay takes
/// that as it does from an older client.
pub(crate) fn own_key_proof(account: &Account) -> Option<KeyProof> {
    account.ratchet_ref().key_proof().ok()
}

/// The relay's answer about a name's way from one key to another.
#[derive(Deserialize)]
struct ServedChain {
    entries: Vec<KtEntry>,
    /// For a key that was only ever a linked device's: a roster of the first entry's account
    /// that lists it.
    #[serde(default)]
    roster: Option<KtRosterEntry>,
    #[serde(default)]
    key_proofs: Vec<KeyProof>,
}

impl ServedChain {
    /// Check that this leads from `from_key` to `latest`, the binding of `hash` in force.
    fn follow(
        self,
        hash: &str,
        from_key: &str,
        latest: &KtEntry,
    ) -> std::result::Result<KeyHistory, &'static str> {
        let entries = self.entries;
        let first = entries.first().ok_or("empty")?;
        if entries.len() > kt_log::MAX_KEY_CHAIN {
            return Err("longer than any relay serves");
        }
        if entries.last() != Some(latest) {
            return Err("it does not end at the binding in force");
        }
        for entry in &entries {
            if entry.username_hash != hash {
                return Err("an entry of another name");
            }
            if !entry.verify_signature() {
                return Err("an entry whose signature does not hold");
            }
        }
        for step in entries.windows(2) {
            let (before, after) = (&step[0], &step[1]);
            if after.seq != before.seq + 1 {
                return Err("a gap");
            }
            let continues = match &after.prev_signing_key {
                Some(prev) => prev == &before.signing_key,
                None => before.released,
            };
            if !continues {
                return Err("an entry that does not follow from the one before it");
            }
        }
        // The key it starts from, and the signing key it is named with there.
        let signer = if first.identity_key == from_key {
            &first.signing_key
        } else {
            let roster = self.roster.as_ref().ok_or("it starts at another key")?;
            roster
                .validate_against(first)
                .map_err(|_| "a roster that is not of the account it starts at")?;
            let listed = roster.devices.iter().find(|d| d.identity_key == from_key);
            &listed.ok_or("a roster without the key")?.signing_key
        };
        let named = entries.iter().map(|e| e.identity_key.as_str());
        let proven = proven_pairs(&self.key_proofs, named.chain([from_key]));
        if proven.iter().any(|(k, s)| k == from_key && s != signer) {
            return Err("its start contradicts the key's own proof");
        }
        let from_signer = signer.clone();
        Ok(KeyHistory {
            entries,
            from_signer,
            proven,
        })
    }
}

impl Client {
    /// How `username` got from `from_key` (an identity key it was bound to, or a linked device
    /// of it) to the binding in force now, verified against the log. For a name that resolves to
    /// another key than the one known for it: [`KeyHistory::same_owner`] tells a primary device
    /// that moved from a name that has a new owner. An error that is not about reaching the
    /// relay means nobody can say, and the name is not to be taken for the key's holder's.
    ///
    /// Two reads; `patient` waits out the relay's rate refusals (see `patience`).
    pub async fn fetch_key_chain(
        &self,
        username: &str,
        from_key: &str,
        patient: bool,
    ) -> Result<KeyChain> {
        let hash = identity_hash_for(username);
        let key = STANDARD_NO_PAD
            .decode(from_key)
            .map_err(|_| ClientError::Protocol("malformed identity key".into()))?;
        let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
        let url = format!("{}/v1/kt/chain/{hash}?from_key={key}", self.base_url);
        let mut wrong = "";
        // Twice: the name may be bound anew between the two reads.
        for _ in 0..2 {
            let resp = self.kt_get(&url, patient).await?;
            if matches!(resp.status().as_u16(), 404 | 405) {
                return Ok(KeyChain::Unsupported);
            }
            if resp.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
                return Err(ClientError::Protocol(
                    "the name changed hands too often since it was bound to this key".into(),
                ));
            }
            let served: ServedChain = resp.error_for_status()?.json().await?;
            if served.entries.is_empty() {
                return Ok(KeyChain::NeverBound);
            }
            let (latest, _, _) = self.fetch_verified_entry_headed(&hash, patient).await?;
            match served.follow(&hash, from_key, &latest) {
                Ok(way) => return Ok(KeyChain::Bindings(way)),
                Err(why) => wrong = why,
            }
        }
        Err(ClientError::Protocol(format!(
            "the bindings the relay served do not hold together: {wrong}"
        )))
    }

    /// Hand the relay this device's own key proof
    /// ([`RatchetEngine::key_proof`](crypto_core::ratchet::RatchetEngine::key_proof)), so that
    /// whoever looks the account up can check its keys belong together. For a key that is in
    /// the relay's log already; what registers one, or publishes a roster, carries the proof
    /// itself. One request, whether the relay has it already or not: call it once per unlock.
    /// Needs no account: a shell makes the proof under the lock that guards it and calls this
    /// without.
    pub async fn publish_key_proof(&self, proof: &KeyProof) -> Result<KeyProofState> {
        #[derive(Deserialize)]
        struct Answer {
            results: Vec<String>,
        }
        let resp = self
            .http
            .post(format!("{}/v1/kt/key-proofs", self.base_url))
            .json(&json!({ "proofs": [proof] }))
            .send()
            .await?;
        if matches!(resp.status().as_u16(), 404 | 405) {
            return Ok(KeyProofState::Unsupported);
        }
        self.note_rate_refusal(&resp);
        if !resp.status().is_success() {
            return Err(ClientError::Status(resp.status().as_u16()));
        }
        let answer: Answer = resp.json().await?;
        Ok(match answer.results.first().map(String::as_str) {
            Some("stored") => KeyProofState::Held,
            _ => KeyProofState::NotTaken,
        })
    }
}

#[cfg(test)]
#[path = "keyproof_tests.rs"]
mod tests;
