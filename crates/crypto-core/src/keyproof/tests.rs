use super::*;

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// Does the public point of `secret` have the sign bit set (so that the scalar is negated)?
fn negative(secret: &[u8; 32]) -> bool {
    let point = EdwardsPoint::mul_base_clamped(*secret);
    point.compress().to_bytes()[31] >> 7 == 1
}

/// Byte for byte what an implementation outside this codebase computes (Signal's XEdDSA
/// document in plain integer arithmetic, with this module's nonce), for a key of each sign.
#[test]
fn known_answers() {
    let signing =
        signing_key_bytes("+ldicJOZekak6GUUJHgO7pYOP+DLIYwUicaIE5cn7sA").expect("a signing key");
    let noise: [u8; 64] = std::array::from_fn(|i| i as u8);
    for (secret, sign_bit, expected) in [
        (
            "1a22f3b4d755308d987ed2d57617b4c1118fc31ff2222adba87e527df66cc5db",
            true,
            "4w0zeYp07P32OrnsH8ij3qGTwV0e60tHtm8QOOS628U/6rKPS5dbAbHKZ7wiJ1hBPHfKg6dzmGTH4e9Fc0MQBA",
        ),
        (
            "fdc49b28f25d290f23b82c9c66adac2850ecb8019517d8d91c3615aea59ef9a9",
            false,
            "jm2Arp4H4hoaJ2kM9oDFuc7/tVHwnVhmBRzHhG9NoG8sDGw1Q/etrnlaeEuukDvBKRWcHNXRBZHGslMoNEKiAQ",
        ),
    ] {
        let secret = hex(secret);
        assert_eq!(negative(&secret), sign_bit);
        assert_eq!(
            vodozemac::base64_encode(sign(&secret, &signing, &noise)),
            expected
        );
    }
}

/// Real accounts, until keys of both signs were met.
#[test]
fn an_account_vouches_for_its_signing_key() {
    let (mut set, mut clear) = (false, false);
    while !(set && clear) {
        let engine = RatchetEngine::new();
        match negative(&engine.identity_secret().unwrap()) {
            true => set = true,
            false => clear = true,
        }
        let proof = engine.key_proof().unwrap();
        assert_eq!(proof.identity_key, engine.identity_key());
        assert_eq!(proof.signing_key, engine.signing_key());
        assert!(verify_key_proof(
            &engine.identity_key(),
            &engine.signing_key(),
            &proof.proof
        ));
        let other = RatchetEngine::new();
        assert!(!verify_key_proof(
            &engine.identity_key(),
            &other.signing_key(),
            &proof.proof
        ));
        assert!(!verify_key_proof(
            &other.identity_key(),
            &engine.signing_key(),
            &proof.proof
        ));
    }
}

#[test]
fn a_thousand_random_keys_sign_and_verify() {
    let signing_key = RatchetEngine::new().signing_key();
    let signing = signing_key_bytes(&signing_key).unwrap();
    let mut signs = [0; 2];
    for _ in 0..1000 {
        let (mut secret, mut noise) = ([0u8; 32], [0u8; 64]);
        rand::rngs::OsRng.fill_bytes(&mut secret);
        rand::rngs::OsRng.fill_bytes(&mut noise);
        signs[negative(&secret) as usize] += 1;
        let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
        assert!(verify_key_proof(
            &vodozemac::base64_encode(public),
            &signing_key,
            &vodozemac::base64_encode(sign(&secret, &signing, &noise)),
        ));
    }
    assert!(signs[0] > 0 && signs[1] > 0, "{signs:?}");
}

/// The proof belongs to the keys, not to the moment: a vault sealed and opened again still
/// makes one for the same pair, and the ratchet's own state is not touched by it.
#[test]
fn a_restored_account_vouches_for_the_same_pair() {
    let mut engine = RatchetEngine::new();
    engine.generate_one_time_keys(50);
    engine.generate_fallback_key();
    let state = engine.export_state().unwrap();
    let restored = RatchetEngine::import_state(&state).unwrap();
    let (a, b) = (engine.key_proof().unwrap(), restored.key_proof().unwrap());
    assert_eq!(a.identity_key, b.identity_key);
    assert_eq!(a.signing_key, b.signing_key);
    assert_ne!(a.proof, b.proof, "fresh noise each time");
    let field = |state: &[u8]| {
        serde_json::from_slice::<serde_json::Value>(state).unwrap()["account"].clone()
    };
    assert_eq!(field(&state), field(&engine.export_state().unwrap()));
}

/// vodozemac hands the identity secret out only inside the account's serialized form. If an
/// update of it ever moves or re-encodes that field, this must fail here, not on a device.
#[test]
fn the_identity_secret_is_where_the_stored_account_has_it() {
    let engine = RatchetEngine::new();
    let json = serde_json::to_value(engine.account_pickle()).unwrap();
    let stored = json["diffie_hellman_key"]
        .as_array()
        .expect("the secret, as an array of its bytes");
    assert_eq!(stored.len(), 32);
    let secret = engine.identity_secret().unwrap();
    for (stored, byte) in stored.iter().zip(*secret) {
        assert_eq!(stored.as_u64(), Some(byte as u64));
    }
    assert_eq!(
        vodozemac::base64_encode(MontgomeryPoint::mul_base_clamped(*secret).to_bytes()),
        engine.identity_key()
    );
}

/// A stored account of another shape gives an error, and nothing of what it held.
#[test]
fn a_stored_account_of_another_shape_is_an_error() {
    for wrong in [
        serde_json::json!({}),
        serde_json::json!({ "diffie_hellman_key": "c2VjcmV0IHNlY3JldA" }),
        serde_json::json!({ "diffie_hellman_key": [7, 7, 7] }),
    ] {
        let error = secret_of(&wrong).unwrap_err().to_string();
        assert!(!error.contains("c2Vj") && !error.contains('7'), "{error}");
    }
}
