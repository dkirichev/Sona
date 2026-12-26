//! The device key: binds the vault to this device when a key store is present.
//!
//! **A store that fails is asked twice.** The key is read anew every time (it is not kept in memory),
//! and to whoever asks, a store that could not be read is one without a key: the vault then stays
//! shut to the right password, and the calls' store starts empty over the one that is there. Such an
//! error was seen to be over a moment later, about once in a hundred unlocks one after the other
//! with a key store on D-Bus. So the first error is not believed; that there is no key, is. The log
//! says which it was, whenever that changes.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use client_core::devicekey::{DeviceKeyError, DeviceKeyProvider};
use crypto_core::DEVICE_KEY_LEN;

type Key = [u8; DEVICE_KEY_LEN];

/// How long after a read that failed the second one is. The session waits meanwhile, as it does for
/// the read itself.
const ONCE_MORE: Duration = Duration::from_millis(300);
/// A read that took this long and failed was one the store asked the user about, who said no. They
/// are not asked again.
const ASKED_SOMEBODY: Duration = Duration::from_secs(1);

/// How the last read ended.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Read {
    Here,
    Absent,
    Failed,
}

static LAST: Mutex<Option<Read>> = Mutex::new(None);

#[cfg(not(target_os = "android"))]
fn store() -> impl DeviceKeyProvider {
    client_core::devicekey::OsKeyring::default()
}

#[cfg(target_os = "android")]
fn store() -> impl DeviceKeyProvider {
    client_core::devicekey::AndroidKeystore
}

// READ-ONLY device-key fetch — never mints a key. Every unlock / re-seal / availability
// path uses this: a locked or not-yet-ready keyring returns None (→ a recoverable failed
// unlock) instead of regenerating the key and destroying the device-bound vault it protects.
// Tests never touch the machine's own key store: a locked one would hold them on a prompt.
pub(crate) fn device_key() -> Option<Key> {
    if cfg!(test) {
        return None;
    }
    read(|| store().get(), &LAST, ONCE_MORE)
}

// Mint-if-absent variant — ONLY for account creation / device linking, never on unlock.
// (It mints only when the store says that there is none, not when it fails: nor does the second try.)
pub(crate) fn device_key_or_create() -> Option<Key> {
    if cfg!(test) {
        return None;
    }
    read(|| store().get_or_create().map(Some), &LAST, ONCE_MORE)
}

/// What `get` gives, asked again after `wait` if it fails, unless it failed `last` time as well: where
/// there is no key store at all, nobody waits for it over and over.
fn read(
    get: impl Fn() -> Result<Option<Key>, DeviceKeyError>,
    last: &Mutex<Option<Read>>,
    wait: Duration,
) -> Option<Key> {
    let before = *last.lock().unwrap();
    let began = Instant::now();
    let mut got = get();
    if let Err(e) = &got {
        if before != Some(Read::Failed) && began.elapsed() < ASKED_SOMEBODY {
            crate::diag!("[key] the key store failed: {e}. Asking again");
            std::thread::sleep(wait);
            got = get();
        }
    }
    let now = match &got {
        Ok(Some(_)) => Read::Here,
        Ok(None) => Read::Absent,
        Err(_) => Read::Failed,
    };
    if last.lock().unwrap().replace(now) != Some(now) {
        match &got {
            Ok(Some(_)) => crate::diag!("[key] this device's key is there"),
            Ok(None) => crate::diag!("[key] the key store has no key of ours"),
            Err(e) => crate::diag!("[key] this device's key cannot be read: {e}"),
        }
    }
    got.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const KEY: Key = [7; DEVICE_KEY_LEN];

    /// What a key store that answers with `answers`, one after the other, is read as, and how many
    /// of them were asked for.
    fn read_from(
        answers: Vec<Result<Option<Key>, &str>>,
        last: &Mutex<Option<Read>>,
    ) -> (Option<Key>, usize) {
        let all = answers.len();
        let left = RefCell::new(answers);
        let get = || {
            let next = left.borrow_mut().remove(0);
            next.map_err(|e| DeviceKeyError::Unavailable(e.into()))
        };
        let got = read(get, last, Duration::from_millis(1));
        (got, all - left.into_inner().len())
    }

    #[test]
    fn a_key_store_that_fails_once_is_asked_again() {
        let last = Mutex::new(Some(Read::Here));
        let got = read_from(vec![Err("no reply"), Ok(Some(KEY))], &last);
        assert_eq!(got, (Some(KEY), 2));
        assert_eq!(*last.lock().unwrap(), Some(Read::Here));
        // Also at the first read of all.
        let got = read_from(vec![Err("no reply"), Ok(Some(KEY))], &Mutex::new(None));
        assert_eq!(got, (Some(KEY), 2));
    }

    #[test]
    fn a_key_that_is_there_or_is_not_is_asked_for_once() {
        let last = Mutex::new(None);
        assert_eq!(read_from(vec![Ok(None), Ok(Some(KEY))], &last), (None, 1));
        assert_eq!(*last.lock().unwrap(), Some(Read::Absent));
        let got = read_from(vec![Ok(Some(KEY)), Ok(None)], &last);
        assert_eq!(got, (Some(KEY), 1));
    }

    /// A device without a key store: the calls' store is saved many times in a call, with the
    /// session held.
    #[test]
    fn a_key_store_that_always_fails_is_waited_for_once() {
        let last = Mutex::new(None);
        let fails = || vec![Err("none"), Err("none"), Ok(Some(KEY))];
        assert_eq!(read_from(fails(), &last), (None, 2));
        assert_eq!(read_from(fails(), &last), (None, 1));
        // It is there after all: like any other from then on.
        assert_eq!(read_from(vec![Ok(Some(KEY))], &last), (Some(KEY), 1));
        assert_eq!(read_from(fails(), &last), (None, 2));
    }

    /// The user was asked to open the key store, and would not.
    #[test]
    fn a_user_who_said_no_is_not_asked_again() {
        let asked = RefCell::new(0);
        let get = || {
            *asked.borrow_mut() += 1;
            std::thread::sleep(ASKED_SOMEBODY);
            Err(DeviceKeyError::Unavailable("dismissed".into()))
        };
        assert_eq!(read(get, &Mutex::new(None), Duration::ZERO), None);
        assert_eq!(*asked.borrow(), 1);
    }
}
