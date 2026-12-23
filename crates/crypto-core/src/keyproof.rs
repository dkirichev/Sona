//! Making a device's key proof: the identity key signs the signing key.
//!
//! What a proof says, its format and its verification are in [`kt_log::keyproof`]. This is
//! the half that needs the secret: an XEdDSA signature
//! (<https://signal.org/docs/specifications/xeddsa/>) with the Curve25519 identity key,
//! put together from ed25519-dalek's signing and curve25519-dalek's scalars.
//!
//! * The signing scalar is the clamped secret, negated if its public point has the sign bit
//!   set: a Curve25519 key says nothing of the sign, so verifiers take the point whose sign is
//!   zero.
//! * The nonce is `H(prefix || message)` as in Ed25519. A Curve25519 secret has no such
//!   prefix, so one is hashed from the scalar and 64 fresh random bytes: with a broken random
//!   source it is still secret and still differs between messages.

use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::montgomery::MontgomeryPoint;
use curve25519_dalek::scalar::{clamp_integer, Scalar};
use ed25519_dalek::hazmat::{raw_sign, ExpandedSecretKey};
use ed25519_dalek::{Digest, Sha512, VerifyingKey};
use rand::RngCore;
use serde::Deserialize;
use subtle::{Choice, ConditionallySelectable};
use zeroize::Zeroizing;

use kt_log::keyproof::{key_proof_message, signing_key_bytes};
pub use kt_log::keyproof::{verify_key_proof, KeyProof, VerifiedKeyProof};

use crate::ratchet::{RatchetEngine, RatchetError};

const NONCE_DOMAIN: &[u8] = b"sona-key-proof-nonce-v1";

impl RatchetEngine {
    /// This device's key proof: its identity key's signature over its signing key. Public, and
    /// true for as long as the keys exist; each call makes another valid signature.
    ///
    /// Fails if the stored account does not hold the secret where it is expected, or if what
    /// came out does not verify — never returns a proof nobody would accept.
    pub fn key_proof(&self) -> Result<KeyProof, RatchetError> {
        let mut noise = Zeroizing::new([0u8; 64]);
        rand::rngs::OsRng.fill_bytes(&mut noise[..]);
        let secret = self.identity_secret()?;
        let signing_key = self.signing_key();
        let signing = signing_key_bytes(&signing_key)
            .ok_or_else(|| RatchetError::State("malformed signing key".into()))?;
        let proof = KeyProof {
            identity_key: self.identity_key(),
            signing_key,
            proof: vodozemac::base64_encode(sign(&secret, &signing, &noise)),
        };
        if proof.verify().is_none() {
            return Err(RatchetError::State("key proof does not verify".into()));
        }
        Ok(proof)
    }

    /// The identity key's secret, which vodozemac gives out only inside the account's
    /// serialized form.
    fn identity_secret(&self) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
        let secret = secret_of(&self.account_pickle())?;
        // The secret of another key would sign for a key that is not ours.
        if vodozemac::base64_encode(MontgomeryPoint::mul_base_clamped(*secret).to_bytes())
            != self.identity_key()
        {
            return Err(RatchetError::State(
                "the stored identity secret is not the identity key's".into(),
            ));
        }
        Ok(secret)
    }
}

/// The Curve25519 secret in a serialized account.
fn secret_of(pickle: &impl serde::Serialize) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    /// The one field wanted; the others are skipped without being copied out.
    #[derive(Deserialize)]
    struct IdentityHalf {
        diffie_hellman_key: [u8; 32],
    }
    let state = |e: serde_json::Error| RatchetError::State(e.to_string());
    // Measured first, then written into a buffer of that size: a growing one would leave
    // copies of the secrets behind that nothing wipes.
    let mut size = Counted(0);
    serde_json::to_writer(&mut size, pickle).map_err(state)?;
    let mut json = Zeroizing::new(Vec::with_capacity(size.0));
    serde_json::to_writer(&mut *json, pickle).map_err(state)?;
    serde_json::from_slice::<IdentityHalf>(&json)
        .map(|half| Zeroizing::new(half.diffie_hellman_key))
        // serde's own message could quote the value it stumbled over.
        .map_err(|_| RatchetError::State("no identity secret in the stored account".into()))
}

/// Counts what is written to it.
struct Counted(usize);

impl std::io::Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// XEdDSA over the key proof's message, by the key pair of `secret`, with `noise` as its 64
/// random bytes.
fn sign(secret: &[u8; 32], signing: &[u8; 32], noise: &[u8; 64]) -> [u8; 64] {
    let clamped = Zeroizing::new(clamp_integer(*secret));
    let scalar = Zeroizing::new(Scalar::from_bytes_mod_order(*clamped));
    let point = EdwardsPoint::mul_base(&scalar);
    let negative = Choice::from(point.compress().to_bytes()[31] >> 7);
    let scalar = Zeroizing::new(Scalar::conditional_select(&scalar, &-*scalar, negative));

    let mut hash = Sha512::new();
    hash.update(NONCE_DOMAIN);
    hash.update(Zeroizing::new(scalar.to_bytes()).as_slice());
    hash.update(noise);
    let digest: Zeroizing<[u8; 64]> = Zeroizing::new(hash.finalize().into());
    let mut key = ExpandedSecretKey {
        scalar: *scalar,
        hash_prefix: [0; 32],
    };
    key.hash_prefix.copy_from_slice(&digest[..32]);

    // The public key is computed from the very scalar that signs: signing for one that is
    // not its own would give the scalar away.
    let public = VerifyingKey::from(&key);
    let message = key_proof_message(&point.to_montgomery().to_bytes(), signing);
    raw_sign::<Sha512>(&key, &message, &public).to_bytes()
}

#[cfg(test)]
mod tests;
