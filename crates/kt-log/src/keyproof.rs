//! A device's identity key vouching for its signing key.
//!
//! Every device has two long-term keys, made together and never changed apart: the
//! Curve25519 **identity key**, which its sessions run on, and the Ed25519 **signing key**,
//! which signs what it publishes (bindings, device records, rosters). A [`KeyProof`] is a
//! signature made with the identity key over the signing key: whoever checks it knows that
//! the holder of the one vouches for the other, and through the signing key's own
//! signatures, for what that key published.
//!
//! The certificate is public and stays true for as long as the keys exist. It names no
//! username, device id or time, so it needs no log entry of its own and never expires.
//!
//! The signature is XEdDSA (<https://signal.org/docs/specifications/xeddsa/>): Ed25519 with
//! the Edwards form of the Curve25519 key, sign bit zero. This crate only checks; making one
//! takes the identity key's secret and lives in `crypto-core`.

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::entry::push_field;

const PROOF_DOMAIN: &[u8] = b"sona-key-proof-v1";

/// A device's identity key, its signing key, and the signature by the first over the second.
/// All three in the wire's base64 (standard alphabet, no padding).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyProof {
    /// The Curve25519 identity key.
    pub identity_key: String,
    /// The Ed25519 signing key it vouches for.
    pub signing_key: String,
    /// The XEdDSA signature over [`key_proof_message`] (64 bytes).
    pub proof: String,
}

impl KeyProof {
    /// Check the signature. The only way to a [`VerifiedKeyProof`].
    pub fn verify(&self) -> Option<VerifiedKeyProof> {
        let (point, identity) = identity_point(&self.identity_key)?;
        let signing = signing_key_bytes(&self.signing_key)?;
        let signature: [u8; 64] = canonical_b64(&self.proof)?;
        VerifyingKey::from(point)
            .verify_strict(
                &key_proof_message(&identity, &signing),
                &Signature::from_bytes(&signature),
            )
            .ok()?;
        Some(VerifiedKeyProof {
            proof: self.clone(),
            identity,
            signing,
        })
    }
}

/// A [`KeyProof`] whose signature holds. Checking costs two scalar multiplications, so it is
/// done once, before any lock is taken, and carried as this type from there on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedKeyProof {
    proof: KeyProof,
    identity: [u8; 32],
    signing: [u8; 32],
}

impl VerifiedKeyProof {
    /// The certificate itself, as it goes over the wire.
    pub fn proof(&self) -> &KeyProof {
        &self.proof
    }

    /// The identity key's bytes.
    pub fn identity(&self) -> &[u8; 32] {
        &self.identity
    }

    /// The signing key's bytes.
    pub fn signing(&self) -> &[u8; 32] {
        &self.signing
    }
}

/// Does `proof` show that the holder of `identity_key` vouches for `signing_key`? All three
/// in base64. `false` for anything malformed: a key or signature that is not the one
/// canonical encoding of its bytes, a coordinate outside the field, a point off the curve or
/// outside the prime-order group.
pub fn verify_key_proof(identity_key: &str, signing_key: &str, proof: &str) -> bool {
    KeyProof {
        identity_key: identity_key.to_string(),
        signing_key: signing_key.to_string(),
        proof: proof.to_string(),
    }
    .verify()
    .is_some()
}

/// The bytes a key proof signs.
pub fn key_proof_message(identity: &[u8; 32], signing: &[u8; 32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(PROOF_DOMAIN.len() + 80);
    v.extend_from_slice(PROOF_DOMAIN);
    push_field(&mut v, identity);
    push_field(&mut v, signing);
    v
}

/// The bytes of an identity key a device can really have: its base64 is the canonical one,
/// and so is the coordinate in it, of a point on the curve in the prime-order group. Each such
/// key has exactly one spelling, so keys compare as bytes.
pub fn identity_key_bytes(b64: &str) -> Option<[u8; 32]> {
    identity_point(b64).map(|(_, bytes)| bytes)
}

fn identity_point(b64: &str) -> Option<(curve25519_dalek::EdwardsPoint, [u8; 32])> {
    let bytes: [u8; 32] = canonical_b64(b64)?;
    let point = MontgomeryPoint(bytes).to_edwards(0)?;
    // The way back yields the reduced coordinate with its top bit clear: any other spelling
    // of the same coordinate differs from it.
    if point.to_montgomery().to_bytes() != bytes {
        return None;
    }
    in_the_group(&point).then_some((point, bytes))
}

/// The bytes of a signing key a device can really have, by the same rules as
/// [`identity_key_bytes`].
pub fn signing_key_bytes(b64: &str) -> Option<[u8; 32]> {
    let bytes: [u8; 32] = canonical_b64(b64)?;
    let point = curve25519_dalek::edwards::CompressedEdwardsY(bytes).decompress()?;
    (point.compress().to_bytes() == bytes && in_the_group(&point)).then_some(bytes)
}

/// Of prime order: what a scalar times the base point is, unless the scalar is zero.
fn in_the_group(point: &curve25519_dalek::EdwardsPoint) -> bool {
    !point.is_small_order() && point.is_torsion_free()
}

/// `N` bytes from the one base64 spelling (standard alphabet, no padding, no stray bits) our
/// own encoder gives them.
pub(crate) fn canonical_b64<const N: usize>(b64: &str) -> Option<[u8; N]> {
    // The longest thing decoded here is a signature: refuse a long string before working on it.
    if b64.len() > 86 {
        return None;
    }
    let bytes: [u8; N] = STANDARD_NO_PAD.decode(b64).ok()?.try_into().ok()?;
    (STANDARD_NO_PAD.encode(bytes) == b64).then_some(bytes)
}

#[cfg(test)]
mod tests;
