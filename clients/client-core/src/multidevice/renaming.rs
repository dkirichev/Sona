//! The relay's part in a change of the username, in steps that each need either the account or the
//! network, and never both: whoever holds the account for the whole app does not hold it while
//! the relay is asked.

use super::*;
use crate::api::account::{claim_behind, release_behind};
use crate::api::keyproof::own_key_proof;
use kt_log::KeyProof;

/// How many one-time keys a new name's mailbox starts with.
const ONE_TIME_KEYS: usize = 20;

/// What a new name is claimed with, signed by the account that is to have it.
pub struct NameClaim {
    entry: KtEntry,
    proof: Option<KeyProof>,
    one_time_keys: Vec<String>,
    fallback_key: String,
}

impl NameClaim {
    /// `name`, claimed for `account`, which goes by another one still. The keys that go along are
    /// new ones of the account's: it is to be on the disk before this is posted.
    pub fn new(account: &mut Account, name: &str) -> Self {
        let one_time_keys = account.ratchet().generate_one_time_keys(ONE_TIME_KEYS);
        let fallback_key = account.ratchet().generate_fallback_key();
        let ratchet = account.ratchet_ref();
        let hash = IdentityHash::from_identifier(name).as_str().to_string();
        let (key, signer) = (ratchet.identity_key(), ratchet.signing_key());
        Self {
            entry: KtEntry::new_claim(hash, key, signer, now(), |p| ratchet.sign(p)),
            proof: own_key_proof(account),
            one_time_keys,
            fallback_key,
        }
    }

    /// The name has a history, of which `current` is the last: claim it behind that. An error if it
    /// is somebody else's.
    pub fn behind(&mut self, account: &Account, current: KtEntry) -> Result<()> {
        self.entry = claim_behind(account, current)?;
        Ok(())
    }
}

impl Client {
    /// Post `claim`. `Some`: the name has a history already, and this is the last of it
    /// ([`NameClaim::behind`]).
    pub async fn claim_name(&self, claim: &NameClaim) -> Result<Option<KtEntry>> {
        let (entry, proof) = (&claim.entry, claim.proof.as_ref());
        let keys = (&claim.one_time_keys, &claim.fallback_key);
        match self.post_register(entry, proof, keys.0, keys.1, None).await {
            Ok(()) => Ok(None),
            Err(ClientError::Status(409)) if entry.seq == 0 => {
                Ok(Some(self.fetch_verified_entry(&entry.username_hash).await?))
            }
            Err(e) => Err(e),
        }
    }

    /// The last of what key transparency has of `name`.
    pub async fn name_entry(&self, name: &str) -> Result<KtEntry> {
        let hash = IdentityHash::from_identifier(name).as_str().to_string();
        self.fetch_verified_entry(&hash).await
    }

    /// Post what [`release_of`] signed.
    pub async fn give_up_name(&self, release: &SignedRelease) -> Result<()> {
        self.post_release(release).await
    }
}

/// A name of ours given up, and the proof of the key that signed that.
pub type SignedRelease = (KtEntry, Option<KeyProof>);

/// `account` gives up the name that `current` binds to it. `None`: it has already.
pub fn release_of(account: &Account, current: KtEntry) -> Result<Option<SignedRelease>> {
    release_behind(account, current)
}
