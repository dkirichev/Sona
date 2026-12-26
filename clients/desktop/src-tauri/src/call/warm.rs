//! What a call needs from the relay before it can ring or answer, asked for all at once.
//!
//! A call seals its offers against pinned rosters, open sessions and known call keys alone
//! (`route`), so whatever of that is missing or may have changed is fetched before: each
//! account's binding and roster, a session for each device that has none, each device's call key.
//! One account after the other, one question after the other, that is a dozen ways to the relay
//! and back for a group of four — on a slow link the time between the button and the first ring.
//! Here all of it goes out together, and takes one way there and back; two when a device is
//! new to us. Where call media goes is asked along with it (`Client::find_call_media`).
//!
//! An answer has even that time to spare: it waits for the starter's word anyway, and warms up
//! meanwhile ([`Warming`]).

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::*;

/// [`warm_call_routes`] for all of `usernames` at once. As best effort as that, account by account:
/// one that cannot be asked about keeps the roster and the sessions there are.
pub(crate) async fn warm_routes_at_once(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    usernames: &[String],
) {
    let known = {
        let s = inner.lock().await;
        if !is_current(&s, client) || s.account.is_none() {
            return;
        }
        devices_of(&s, usernames)
    };
    // The call keys of the devices we know of go along with the question which there are.
    let listed = usernames.iter().filter(|name| known.contains_key(*name));
    let keys = warm_keys(inner, client, listed.cloned().collect());
    // And where the media goes, which every room of the call would ask by itself. (Nothing that
    // rings waits for it.)
    let media = client.clone();
    eng().spawn(async move { media.find_call_media().await });
    tokio::join!(warm_devices(inner, client, usernames), keys);
    // An account with other devices than we knew of: those have call keys, too.
    let changed: Vec<String> = {
        let mut s = inner.lock().await;
        let now = devices_of(&s, usernames);
        let changed = usernames.iter().filter(|name| {
            let devices = now.get(*name);
            devices.is_some() && devices != known.get(*name)
        });
        let changed: Vec<String> = changed.cloned().collect();
        for username in &changed {
            s.call_bindings.remove(username);
        }
        changed
    };
    warm_keys(inner, client, changed).await;
}

/// Every account's call keys (one asked about lately is not again).
async fn warm_keys(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, usernames: Vec<String>) {
    let mut each = tokio::task::JoinSet::new();
    for username in usernames {
        let (inner, client) = (inner.clone(), client.clone());
        each.spawn(async move { warm_call_bindings(&inner, &client, &username).await });
    }
    while each.join_next().await.is_some() {}
}

/// The devices on each account's pinned roster, of those that have one.
fn devices_of(s: &Session, usernames: &[String]) -> HashMap<String, Vec<String>> {
    let pinned = usernames.iter().filter_map(|username| {
        let pin = s.history.pinned_roster(username)?;
        let devices = pin.devices.iter().map(|d| d.device_id.clone()).collect();
        Some((username.clone(), devices))
    });
    pinned.collect()
}

/// Every account's verified roster, and a session for each device that has none.
async fn warm_devices(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, usernames: &[String]) {
    if !inner.lock().await.multi_device {
        return;
    }
    let answers = client.fetch_accounts_devices(usernames).await;
    let missing = {
        let mut s = inner.lock().await;
        if !is_current(&s, client) {
            return;
        }
        let mut missing = Vec::new();
        for (username, answer) in usernames.iter().zip(answers) {
            let Ok((resolved, update)) = answer else {
                continue;
            };
            // (Refused: an answer older than the pin we trust. That one stays.)
            let applied = s.history.apply_resolved(username, &resolved, &update);
            let Some(account) = s.account.as_ref().filter(|_| applied.is_ok()) else {
                continue;
            };
            missing.extend(client.missing_device_sessions(account, username, &resolved));
            if account.account_id() == username {
                s.history.adopt_self(&resolved);
            }
        }
        s.change_for_later().soon(inner, KEPT_WITHIN);
        // Which of their devices may ring this one while it is locked.
        refresh_call_screen(&mut s);
        missing
    };
    if missing.is_empty() {
        return;
    }
    let fetched = client.fetch_device_bundles(&missing).await;
    let mut s = inner.lock().await;
    if fetched.is_empty() || !is_current(&s, client) {
        return;
    }
    let Some(account) = s.account.as_mut() else {
        return;
    };
    if client.install_device_sessions(account, &fetched) > 0 {
        s.change_for_later().soon(inner, KEPT_WITHIN);
    }
}

/// What was looked up is on the disk by then at the latest. The offers that follow have to be there
/// before they are posted, and take it along; for its own sake nothing waits for the disk.
const KEPT_WITHIN: Duration = Duration::from_secs(5);

/// How long a finished warm-up stands before its answers are asked for again.
const GOOD_FOR: Duration = Duration::from_secs(10);

/// A warm-up begun before it is needed.
#[derive(Clone, Default)]
pub(crate) struct Warming(Option<(watch::Receiver<Option<Instant>>, Vec<String>)>);

impl Warming {
    /// Begin one for `usernames`.
    pub(crate) fn begin(
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        usernames: Vec<String>,
    ) -> Self {
        let (done, finished) = watch::channel(None);
        let (inner, client, names) = (inner.clone(), client.clone(), usernames.clone());
        eng().spawn(async move {
            warm_routes_at_once(&inner, &client, &names).await;
            let _ = done.send(Some(Instant::now()));
        });
        Warming(Some((finished, usernames)))
    }

    /// `usernames` are warm: by this one if it was for them and is no older than a moment, else by
    /// one made now.
    pub(crate) async fn finish(
        self,
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        usernames: &[String],
    ) {
        if let Some((mut finished, names)) = self.0 {
            if names == usernames {
                let at = finished.wait_for(Option::is_some).await;
                if at.is_ok_and(|at| at.is_some_and(|at| at.elapsed() < GOOD_FOR)) {
                    return;
                }
            }
        }
        warm_routes_at_once(inner, client, usernames).await;
    }
}
