//! The device key: binds the vault to this device when a key store is present.

use client_core::devicekey::DeviceKeyProvider as _;
use crypto_core::DEVICE_KEY_LEN;

// READ-ONLY device-key fetch — never mints a key. Every unlock / re-seal / availability
// path uses this: a locked or not-yet-ready keyring returns None (→ a recoverable failed
// unlock) instead of regenerating the key and destroying the device-bound vault it protects.
// Tests never touch the machine's own key store: a locked one would hold them on a prompt.
#[cfg(not(target_os = "android"))]
pub(crate) fn device_key() -> Option<[u8; DEVICE_KEY_LEN]> {
    if cfg!(test) {
        return None;
    }
    let store = client_core::devicekey::OsKeyring::default();
    store.get().ok().flatten()
}

#[cfg(target_os = "android")]
pub(crate) fn device_key() -> Option<[u8; DEVICE_KEY_LEN]> {
    client_core::devicekey::AndroidKeystore.get().ok().flatten()
}

// Mint-if-absent variant — ONLY for account creation / device linking, never on unlock.
#[cfg(not(target_os = "android"))]
pub(crate) fn device_key_or_create() -> Option<[u8; DEVICE_KEY_LEN]> {
    if cfg!(test) {
        return None;
    }
    let store = client_core::devicekey::OsKeyring::default();
    store.get_or_create().ok()
}

#[cfg(target_os = "android")]
pub(crate) fn device_key_or_create() -> Option<[u8; DEVICE_KEY_LEN]> {
    client_core::devicekey::AndroidKeystore.get_or_create().ok()
}
