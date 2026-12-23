use curve25519_dalek::constants::{ED25519_BASEPOINT_POINT, EIGHT_TORSION, X25519_BASEPOINT};
use curve25519_dalek::edwards::EdwardsPoint;

use super::*;
use crate::b64e;

const SIGNING: &str = "+ldicJOZekak6GUUJHgO7pYOP+DLIYwUicaIE5cn7sA";

/// (identity key, proof): made outside this codebase, by an implementation of Signal's
/// XEdDSA document in plain integer arithmetic that also reproduces Signal's own published
/// signature, and accepted by OpenSSL's Ed25519 after the change of coordinates. For a key whose
/// point has the sign bit set and one whose point has not; of each pair, the first has its
/// nonce derived as `crypto-core` does, the second exactly as Signal's document does.
const KNOWN: [(&str, &str); 4] = [
    (
        "3GQxcXzvI5B5Gy1jVgToTly7mEWw9Piv/rJSf0APuHs",
        "4w0zeYp07P32OrnsH8ij3qGTwV0e60tHtm8QOOS628U/6rKPS5dbAbHKZ7wiJ1hBPHfKg6dzmGTH4e9Fc0MQBA",
    ),
    (
        "3GQxcXzvI5B5Gy1jVgToTly7mEWw9Piv/rJSf0APuHs",
        "wSd+dQt8QHIitMzQScr7biuXXMHjD3KzYrW11nuW8CZ+hsL0icKCsKyVZ44hJP7BG7aEhAsZH/07pidGdcn/DA",
    ),
    (
        "jcvHtPJp8/3OJUOgMeIualE0pteNLGhm2fnOoKuXbGY",
        "jm2Arp4H4hoaJ2kM9oDFuc7/tVHwnVhmBRzHhG9NoG8sDGw1Q/etrnlaeEuukDvBKRWcHNXRBZHGslMoNEKiAQ",
    ),
    (
        "jcvHtPJp8/3OJUOgMeIualE0pteNLGhm2fnOoKuXbGY",
        "Gq6mtSByGXju15TJjKykSR2SMhsldkVfEpn64r73GBfW6Rtrg/L9rpvGWYFFrAXTvKZeFyLUssz/VUWfrP8IAw",
    ),
];

fn bytes<const N: usize>(b64: &str) -> [u8; N] {
    canonical_b64(b64).expect("a literal of this file")
}

#[test]
fn known_proofs_verify() {
    for (identity, proof) in KNOWN {
        assert!(verify_key_proof(identity, SIGNING, proof), "{identity}");
        let verified = KeyProof {
            identity_key: identity.into(),
            signing_key: SIGNING.into(),
            proof: proof.into(),
        }
        .verify()
        .unwrap();
        assert_eq!(verified.identity(), &bytes::<32>(identity));
        assert_eq!(verified.signing(), &bytes::<32>(SIGNING));
    }
}

#[test]
fn a_proof_holds_for_its_two_keys_and_no_others() {
    let (first, proof) = KNOWN[0];
    let (second, _) = KNOWN[2];
    assert!(
        !verify_key_proof(second, SIGNING, proof),
        "another identity"
    );
    let other_signing = b64e(ED25519_BASEPOINT_POINT.compress().as_bytes());
    assert!(signing_key_bytes(&other_signing).is_some());
    assert!(
        !verify_key_proof(first, &other_signing, proof),
        "another signer"
    );
}

#[test]
fn any_changed_bit_breaks_it() {
    let (identity, proof) = KNOWN[2];
    for bit in 0..512 {
        let mut sig: [u8; 64] = bytes(proof);
        sig[bit / 8] ^= 1 << (bit % 8);
        assert!(
            !verify_key_proof(identity, SIGNING, &b64e(&sig)),
            "signature bit {bit}"
        );
    }
    for bit in 0..256 {
        let mut key: [u8; 32] = bytes(identity);
        key[bit / 8] ^= 1 << (bit % 8);
        assert!(
            !verify_key_proof(&b64e(&key), SIGNING, proof),
            "identity bit {bit}"
        );
        let mut key: [u8; 32] = bytes(SIGNING);
        key[bit / 8] ^= 1 << (bit % 8);
        assert!(
            !verify_key_proof(identity, &b64e(&key), proof),
            "signer bit {bit}"
        );
    }
}

/// The scalar half of a signature counts modulo the group's order: the same number written
/// a second way is refused.
#[test]
fn a_proof_has_one_spelling() {
    let (identity, proof) = KNOWN[2];
    let mut sig: [u8; 64] = bytes(proof);
    // The order, little endian.
    let order: [u8; 32] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde,
        0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ];
    let mut carry = 0u16;
    for (byte, add) in sig[32..].iter_mut().zip(order) {
        carry += *byte as u16 + add as u16;
        *byte = carry as u8;
        carry >>= 8;
    }
    assert!(!verify_key_proof(identity, SIGNING, &b64e(&sig)));

    for wrong in [
        String::new(),
        format!("{proof}=="),
        format!(" {proof}"),
        proof.replace('/', "_"),
        proof[..85].to_string(),
        // The last character carries four bits that must be zero.
        format!("{}R", &proof[..85]),
        "A".repeat(100_000),
    ] {
        assert!(
            !verify_key_proof(identity, SIGNING, &wrong),
            "{:.90}",
            wrong
        );
    }
}

#[test]
fn an_identity_key_has_one_spelling() {
    let (key, _) = KNOWN[0];
    assert!(identity_key_bytes(key).is_some());
    for wrong in [
        String::new(),
        format!("{key}="),
        format!("{key}\n"),
        key.replace('/', "_"),
        key[..42].to_string(),
        // The last character carries two bits that must be zero.
        format!("{}t", &key[..42]),
    ] {
        assert!(identity_key_bytes(&wrong).is_none(), "{wrong}");
        assert!(signing_key_bytes(&wrong).is_none(), "{wrong}");
    }

    // Curve25519 ignores the top bit: with it, the same key again.
    let mut top_bit: [u8; 32] = bytes(key);
    top_bit[31] |= 0x80;
    assert!(identity_key_bytes(&b64e(&top_bit)).is_none());

    // And it reduces the coordinate: nine, and nine plus the field's prime.
    assert!(identity_key_bytes(&b64e(X25519_BASEPOINT.as_bytes())).is_some());
    let mut unreduced = [0xff; 32];
    unreduced[0] = 0xed + 9;
    unreduced[31] = 0x7f;
    assert!(
        MontgomeryPoint(unreduced) == X25519_BASEPOINT,
        "the same key"
    );
    assert!(identity_key_bytes(&b64e(&unreduced)).is_none());
}

#[test]
fn keys_that_no_secret_makes_are_refused() {
    // Small order, and a real key moved by a point of small order: X25519 agrees on the
    // same secret with both, so they would be a second name for one key.
    for torsion in EIGHT_TORSION {
        assert!(identity_key_bytes(&b64e(torsion.to_montgomery().as_bytes())).is_none());
        assert!(signing_key_bytes(&b64e(torsion.compress().as_bytes())).is_none());
    }
    let moved: EdwardsPoint = ED25519_BASEPOINT_POINT + EIGHT_TORSION[1];
    assert!(identity_key_bytes(&b64e(moved.to_montgomery().as_bytes())).is_none());
    assert!(signing_key_bytes(&b64e(moved.compress().as_bytes())).is_none());

    // On the curve's twist, not the curve.
    let mut two = [0; 32];
    two[0] = 2;
    assert!(MontgomeryPoint(two).to_edwards(0).is_none());
    assert!(identity_key_bytes(&b64e(&two)).is_none());
    // Minus one, where the map between the two forms divides by zero.
    let mut minus_one = [0xff; 32];
    minus_one[0] = 0xec;
    minus_one[31] = 0x7f;
    assert!(identity_key_bytes(&b64e(&minus_one)).is_none());
}

#[test]
fn the_message_is_pinned() {
    let message = key_proof_message(&[1; 32], &[2; 32]);
    let mut expected = b"sona-key-proof-v1".to_vec();
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 32]);
    expected.extend_from_slice(&[1; 32]);
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 32]);
    expected.extend_from_slice(&[2; 32]);
    assert_eq!(message, expected);
}

#[test]
fn the_wire_form_is_three_strings() {
    let (identity, proof) = KNOWN[0];
    let json =
        format!(r#"{{"identity_key":"{identity}","signing_key":"{SIGNING}","proof":"{proof}"}}"#);
    let parsed: KeyProof = serde_json::from_str(&json).unwrap();
    assert!(parsed.verify().is_some());
    assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
}
