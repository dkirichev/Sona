//! Keyed local encryption for bulk client data (chat history, contacts).
//!
//! Unlike the [`vault`](crate::vault), which is password-sealed (Argon2id) and opened
//! once at unlock, this is a cheap symmetric AEAD under the account's stable `data_key`.
//! It re-encrypts on every save without the memory-hard KDF cost — the vault already
//! protects the `data_key` itself at rest.
//!
//! Format: `nonce(24) || XChaCha20-Poly1305 ciphertext`.

use chacha20poly1305::{
    aead::{Aead, AeadInPlace, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Encrypt `plaintext` under a 32-byte key. A fresh random nonce is used each call.
pub fn seal(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    seal_written(key, plaintext.len(), |blob| {
        blob.extend_from_slice(plaintext)
    })
}

/// [`seal`] what `write` appends, about `size` bytes, in the place it is written to: a history of
/// many megabytes is not copied twice on its way to the disk.
pub fn seal_written(key: &[u8; 32], size: usize, write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let mut blob = Vec::with_capacity(NONCE_LEN + size + TAG_LEN);
    blob.extend_from_slice(&nonce);
    write(&mut blob);
    let tag = XChaCha20Poly1305::new(key.into())
        .encrypt_in_place_detached(XNonce::from_slice(&nonce), b"", &mut blob[NONCE_LEN..])
        .expect("XChaCha20-Poly1305 encryption does not fail");
    blob.extend_from_slice(&tag);
    blob
}

/// Decrypt a blob produced by [`seal`]. Returns `None` on a wrong key or tampering.
pub fn open(key: &[u8; 32], blob: &[u8]) -> Option<Vec<u8>> {
    if blob.len() < NONCE_LEN {
        return None;
    }
    let (nonce, ct) = blob.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher.decrypt(XNonce::from_slice(nonce), ct).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_wrong_key_fails() {
        let key = [3u8; 32];
        let blob = seal(&key, b"chat history bytes");
        assert_eq!(open(&key, &blob).unwrap(), b"chat history bytes");
        assert!(open(&[4u8; 32], &blob).is_none()); // wrong key
        assert!(!blob.windows(4).any(|w| w == b"chat")); // no plaintext in blob
    }

    /// Byte for byte what encrypting a copy gives: earlier versions open it, and it theirs.
    #[test]
    fn sealed_in_place_is_the_same_blob() {
        let key = [7u8; 32];
        for text in [b"".as_slice(), b"x", &[9u8; 5000]] {
            let blob = seal_written(&key, 10, |out| out.extend_from_slice(text));
            let nonce = XNonce::from_slice(&blob[..NONCE_LEN]);
            let copied = XChaCha20Poly1305::new((&key).into()).encrypt(nonce, text);
            assert_eq!(&blob[NONCE_LEN..], copied.unwrap());
            assert_eq!(open(&key, &blob).unwrap(), text);
        }
    }

    #[test]
    fn tamper_is_rejected() {
        let key = [5u8; 32];
        let mut blob = seal(&key, b"x");
        let n = blob.len() - 1;
        blob[n] ^= 0xff;
        assert!(open(&key, &blob).is_none());
    }
}
