//! The new device's side of linking: from the code on its screen to its chat list.
//!
//! The device mints its keys, shows a code, and waits for the primary to approve it. It waits by
//! itself: nothing is to be pressed here once the code is shown. What it needs for that — its own
//! keys and what is in the code — lies in one sealed file until it is a device of the account
//! (`linking.bin`, under the password that was typed here), so a phone that puts the app away
//! while its owner looks for the other one goes on with the same code.
//!
//! The password is typed once. It seals this device's vault, and it opens what the primary puts
//! down; only if it does not (it was mistyped here, where nothing can check it) is it asked for
//! again, and the vault then goes under the right one.

use client_core::history::handover::Piece;
use client_core::multidevice::{FoundLink, LinkRequest};
use crypto_core::localbox;
use zeroize::Zeroizing;

use crate::*;

/// A linking under way on this (new) device.
pub(crate) struct PendingLink {
    /// Its fresh keys (`None` only once it is a device of the account).
    account: Option<Account>,
    req: LinkRequest,
    /// The password its vault is sealed under.
    password: Zeroizing<String>,
    /// Its first one-time keys, sealed for the primary, until they are on the relay.
    keys: Option<Piece>,
    /// What the primary put down, once it is there.
    found: Option<FoundLink>,
}

/// One at a time looks for the approval; the session holds the way to it.
pub(crate) type SharedLink = Arc<Mutex<PendingLink>>;

/// `linking.bin`: the vault, and what is waited for, sealed under its data key.
#[derive(Serialize, Deserialize)]
struct Kept {
    vault: Vec<u8>,
    waiting: Vec<u8>,
    /// Given up. It is kept for the case that the same account is tried again: the primary may
    /// have this device in its list already.
    #[serde(default)]
    off: bool,
}

#[derive(Serialize, Deserialize)]
struct Waiting {
    req: LinkRequest,
    keys: Option<Piece>,
    /// When the code was made.
    made: u64,
}

/// What a code leads to is on the relay for seven days.
const CODE_SECS: u64 = 6 * 86_400;

fn path(s: &Session) -> PathBuf {
    s.data_dir.join("linking.bin")
}

fn read(s: &Session) -> Option<Kept> {
    serde_json::from_slice(&std::fs::read(path(s)).ok()?).ok()
}

fn write(s: &Session, kept: &Kept) -> Result<(), String> {
    let kept = serde_json::to_vec(kept).map_err(|e| e.to_string())?;
    crate::privfile::write_private(&path(s), &kept).map_err(|e| e.to_string())
}

/// Is there a linking to go on with?
pub(crate) fn unfinished(s: &Session) -> bool {
    s.pending_link.is_some() || read(s).is_some_and(|k| !k.off)
}

/// This device belongs to an account now.
pub(crate) fn forget(s: &mut Session) {
    s.pending_link = None;
    let _ = std::fs::remove_file(path(s));
}

/// It was given up.
fn give_up(s: &mut Session) {
    s.pending_link = None;
    let Some(mut kept) = read(s) else {
        return;
    };
    kept.off = true;
    if write(s, &kept).is_err() {
        forget(s);
    }
}

fn keep(s: &Session, account: &Account, waiting: &Waiting) -> Result<(), String> {
    let vault = account.reseal().map_err(|e| e.to_string())?;
    let waiting = serde_json::to_vec(waiting).map_err(|e| e.to_string())?;
    let waiting = localbox::seal(&account.data_key(), &waiting);
    write(
        s,
        &Kept {
            vault,
            waiting,
            off: false,
        },
    )
}

fn kept(s: &Session, password: &str) -> Result<(Account, Waiting), String> {
    let kept = read(s).ok_or("no linking in progress")?;
    let account =
        unlock_bound(password, device_key().as_ref(), &kept.vault).map_err(|_| "wrong password")?;
    let waiting = localbox::open(&account.data_key(), &kept.waiting)
        .and_then(|w| serde_json::from_slice(&w).ok())
        .ok_or("no linking in progress")?;
    Ok((account, waiting))
}

/// From now on [`look`] looks for the approval. Returns the code.
async fn begin(
    s: &mut Session,
    client: &Client,
    account: Account,
    waiting: Waiting,
    password: &str,
) -> Result<String, String> {
    let code = serde_json::to_string(&waiting.req).map_err(|e| e.to_string())?;
    let mut link = PendingLink {
        account: Some(account),
        req: waiting.req,
        password: Zeroizing::new(password.to_string()),
        keys: waiting.keys,
        found: None,
    };
    // On the relay before anybody can scan the code; if not now, then while it is waited.
    let _ = tokio::time::timeout(KEYS_WAIT, leave_keys(client, &mut link)).await;
    s.pending_link = Some(Arc::new(Mutex::new(link)));
    Ok(code)
}

/// The code is not held back longer than this for the keys.
const KEYS_WAIT: std::time::Duration = std::time::Duration::from_secs(4);

async fn leave_keys(client: &Client, link: &mut PendingLink) {
    if let Some(keys) = &link.keys {
        if client.put_piece(&keys.id, keys.bytes()).await.is_ok() {
            link.keys = None;
        }
    }
}

/// (New device) Begin linking to an existing account: this device's keys, and the code (as JSON)
/// that the primary is to scan. `password` is the account's: it seals this device's vault and
/// opens the chats. A code made here before and not used gives way to this one; the device stays
/// the same, so that the primary has it once in its list.
#[tauri::command]
pub async fn link_start(
    state: tauri::State<'_, AppState>,
    username: String,
    password: String,
) -> Result<String, String> {
    start(&state.inner, username.trim(), &password).await
}

pub(crate) async fn start(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    password: &str,
) -> Result<String, String> {
    if username.is_empty() {
        return Err("enter your account username".into());
    }
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    if !detect_capabilities(&client).await {
        return Err("this relay does not support multi-device".into());
    }
    // Fail a wrong password BEFORE any QR exists. On a relink (revoked device) or a
    // lock-screen link this install still holds a vault, so the entered password must
    // open it — otherwise a typo only surfaces at the end. A fresh install has nothing local to
    // check against; there the only proof of the password is what the primary puts down.
    if let Ok(blob) = std::fs::read(s.vault_path()) {
        match unlock_bound(password, device_key().as_ref(), &blob) {
            Ok(acct) if acct.account_id() == username => {}
            Ok(acct) => {
                return Err(format!(
                    "this device belongs to \"{}\" — enter that username, or clear the app data to link a different account",
                    acct.account_id()
                ));
            }
            Err(_) => return Err("wrong password".into()),
        }
    }
    let earlier = kept(&s, password).ok();
    let earlier = earlier.filter(|(account, _)| account.account_id() == username);
    let (account, mut req) = match earlier {
        Some((account, waiting)) => {
            let req = client.renew_link_request(&waiting.req);
            (account, req)
        }
        // A fresh Olm identity for THIS device (its own keys — never the account keys).
        None => {
            let key = device_key_or_create();
            let made = create_account_with_username_bound(username, password, key.as_ref());
            let (account, _) = made.map_err(|e| e.to_string())?;
            let req = client.create_link_request(&account);
            (account, req)
        }
    };
    // Hardware attestation (Android): mint a chain bound to this request and park it on
    // the relay BEFORE the QR exists — the QR carries only the capability id. Both the
    // Keystore mint and a failed upload degrade to "no attestation", never to a failed
    // link: the verdict is advisory and desktop linkers never have one either.
    let challenge =
        client_core::attest::link_attest_challenge(&req.device_id, &req.record.identity_key);
    let chain = tokio::task::spawn_blocking(move || crate::hw_attest::chain(&challenge))
        .await
        .ok()
        .flatten();
    if let Some(chain) = chain {
        if let Err(e) = client.attach_link_attestation(&mut req, &chain).await {
            crate::diag!("[hw-attest] upload failed, linking without attestation: {e}");
        }
    }
    crate::cmd::unlock_steps::remember_multi_device(&mut s, true);
    fresh(&mut s, &client, account, req, password).await
}

/// `req`, just made, is on the disk with its first keys, and waited for.
async fn fresh(
    s: &mut Session,
    client: &Client,
    mut account: Account,
    req: LinkRequest,
    password: &str,
) -> Result<String, String> {
    let keys = client.first_keys(&mut account, &req);
    let waiting = Waiting {
        keys: Some(keys.map_err(|e| e.to_string())?),
        req,
        made: now_secs(),
    };
    keep(s, &account, &waiting)?;
    begin(s, client, account, waiting, password).await
}

/// (New device) The app was closed while the code was on the screen: open what was kept and show
/// the same code again.
#[tauri::command]
pub async fn link_resume(
    state: tauri::State<'_, AppState>,
    password: String,
) -> Result<String, String> {
    resume(&mut *state.inner.lock().await, &password).await
}

pub(crate) async fn resume(s: &mut Session, password: &str) -> Result<String, String> {
    let client = s.client.clone().ok_or("not configured")?;
    let (account, waiting) = kept(s, password)?;
    crate::cmd::unlock_steps::remember_multi_device(s, true);
    if now_secs() >= waiting.made + CODE_SECS {
        let req = client.renew_link_request(&waiting.req);
        return fresh(s, &client, account, req, password).await;
    }
    begin(s, &client, account, waiting, password).await
}

/// (New device) Give the linking up.
#[tauri::command]
pub async fn link_cancel(state: tauri::State<'_, AppState>) -> Result<(), String> {
    give_up(&mut *state.inner.lock().await);
    Ok(())
}

/// (New device) Look whether the primary has approved this device and, once it has, become a
/// device of the account. The page asks every few seconds while the code shows. `password`: typed
/// again, after the first was found to be wrong.
#[tauri::command]
pub async fn link_look(
    state: tauri::State<'_, AppState>,
    password: Option<String>,
) -> Result<LinkLookView, String> {
    look(&state.inner, password).await
}

pub(crate) async fn look(
    inner: &Arc<Mutex<Session>>,
    password: Option<String>,
) -> Result<LinkLookView, String> {
    let (client, link) = {
        let s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        (
            client,
            s.pending_link.clone().ok_or("no linking in progress")?,
        )
    };
    let mut held = link.lock().await;
    let pending = &mut *held;
    leave_keys(&client, pending).await;
    if pending.found.is_none() {
        pending.found = client
            .find_link(&pending.req)
            .await
            .map_err(|e| e.to_string())?;
    }
    let (Some(found), Some(account)) = (&pending.found, &pending.account) else {
        return Ok(LinkLookView::of("waiting"));
    };
    let typed = password.map_or_else(|| pending.password.clone(), Zeroizing::new);
    let opened = client.open_link(account, &pending.req, found, &typed).await;
    let mut result = match opened {
        Ok(r) => r,
        Err(client_core::ClientError::WrongPassword) => {
            return Ok(LinkLookView::of("password"));
        }
        Err(e) => return Err(e.to_string()),
    };
    result.stickers.retain(crate::stickers::can_be_shown);
    let mut s = inner.lock().await;
    // Given up, or begun anew, while this was under way?
    let same = |mine: &SharedLink| Arc::ptr_eq(mine, &link);
    if !s.pending_link.as_ref().is_some_and(same) {
        return Err("no linking in progress".into());
    }
    let Some(mut account) = pending.account.take() else {
        return Err("no linking in progress".into());
    };
    if let Err(e) = seal_under(&mut account, &pending.password, &typed) {
        pending.account = Some(account);
        return Err(e);
    }
    let id = account.account_id().to_string();
    super::setup::begin_here(&mut s, account, result.history);
    s.take_stickers(&result.stickers, result.own_stickers);
    s.unlock_seq = s.unlock_seq.wrapping_add(1);
    crate::cmd::unlock_steps::remember_multi_device(&mut s, true);
    // What the person set, before anything is opened here: no receipts, for one.
    super::own::follow(inner, &mut s, false);
    // On the disk before the relay hears of this device: a key it hands out has to be here.
    s.persist()?;
    drop_old_ways_in(&mut s);
    forget(&mut s);
    spawn_subscriber(inner, &mut s);
    // Its one-time keys and its key proof, until they are there.
    crate::cmd::unlock_steps::spawn(inner, s.unlock_seq);
    // Its first word to the primary, and the rest of the chats.
    super::handover::kick(inner, &mut s);
    drop(s);
    at_home(inner, &client);
    Ok(LinkLookView {
        state: "done".into(),
        account_id: Some(id),
        history_synced: result.history_synced,
    })
}

/// The vault was made under what was typed first (`was`), and what opened the chats is `is`: from
/// now on the account's password opens it, as on every other device.
fn seal_under(account: &mut Account, was: &str, is: &str) -> Result<(), String> {
    if was != is {
        let resealed = account.rekey(is, device_key().as_ref());
        resealed.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A device that was unlinked and is linked again had a vault before, and its PIN, its fingerprint
/// and the like open that one: the lock screen would offer them and turn the right PIN down. They
/// are set up anew.
fn drop_old_ways_in(s: &mut Session) {
    let ways = [s.quick_pin_path(), s.quick_auto_path(), s.quick_bio_path()];
    if !ways.iter().any(|way| way.exists()) {
        return;
    }
    for way in ways {
        let _ = std::fs::remove_file(way);
    }
    (s.prefs.auto_unlock, s.prefs.bio_enabled) = (false, false);
    s.prefs.pin_attempts = 0;
    let _ = s.save_prefs();
}

/// What an unlock starts too, for a device that was just linked.
fn at_home(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    // Resolve the delivery-mode default now (mirrors register + unlock) — a freshly
    // (re)linked device, an Android phone especially, should adopt "push only" when the
    // relay can wake it instead of sitting on "connection" until the next app restart.
    // Push registration also kicks the async FCM-token fetch, whose arrival re-runs the
    // auto-default.
    spawn_push_registration(inner);
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move {
        maybe_auto_delivery_mode(&inner).await;
        // A freshly linked device has a new device id, so its call-control key must be
        // (re)published under it before anyone can seal a capsule to this phone.
        ensure_call_identity(&inner, &client).await;
        // As an unlock does: only the primary has heard of this device and has a session
        // with it. The account's others are told of a call taken here over one of their own,
        // and who may ring this device while it is locked is known from rosters, which do
        // not come with the history.
        warm_call_screen(&inner, &client).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::unlock_steps_tests::locked;

    const RIGHT: &str = "Alice-Password-123!";
    const MISTYPED: &str = "Alice-Pasword-1234!";

    fn there(code: &str) -> LinkRequest {
        serde_json::from_str(code).unwrap()
    }

    #[tokio::test]
    async fn a_code_survives_the_app_being_closed_and_the_device_stays_the_same() {
        let (inner, _, _asked) = locked("alice");
        let code = start(&inner, "alice", RIGHT).await.unwrap();
        assert!(there(&code).takes_parts());
        // Closed, and opened again.
        let dir = inner.lock().await.data_dir.clone();
        let mut again = Session {
            client: inner.lock().await.client.clone(),
            data_dir: dir,
            ..Session::default()
        };
        assert!(unfinished(&again));
        let wrong = resume(&mut again, MISTYPED).await;
        assert_eq!(wrong.unwrap_err(), "wrong password");
        assert_eq!(resume(&mut again, RIGHT).await.unwrap(), code);
        // A new code, for the same device: in the primary's list it is there once.
        let renewed = start(&inner, "alice", RIGHT).await.unwrap();
        let (old, new) = (there(&code), there(&renewed));
        assert_eq!(old.device_id, new.device_id);
        assert_eq!(old.record.identity_key, new.record.identity_key);
        assert_ne!(old.provisioning_id, new.provisioning_id);
        assert_ne!(old.link_secret_b64, new.link_secret_b64);
        // Given up, it is not gone on with by itself; tried again, it is still the same device.
        give_up(&mut *inner.lock().await);
        assert!(!unfinished(&*inner.lock().await));
        let again = start(&inner, "alice", RIGHT).await.unwrap();
        assert_eq!(there(&again).device_id, new.device_id);
        assert!(unfinished(&*inner.lock().await));
        // For somebody else's name it is another one.
        let other = start(&inner, "bob", RIGHT).await.unwrap();
        assert_ne!(there(&other).device_id, new.device_id);
        let mut s = inner.lock().await;
        forget(&mut s);
        assert!(!unfinished(&s));
        assert!(resume(&mut s, RIGHT).await.is_err());
    }

    #[tokio::test]
    async fn a_device_that_is_linked_again_does_not_offer_the_pin_of_before() {
        let (inner, _, _asked) = locked("alice");
        let mut s = inner.lock().await;
        let ways = [s.quick_pin_path(), s.quick_auto_path(), s.quick_bio_path()];
        for way in &ways {
            std::fs::write(way, b"wraps the key of the vault that was here").unwrap();
        }
        (s.prefs.auto_unlock, s.prefs.bio_enabled) = (true, true);
        drop_old_ways_in(&mut s);
        assert!(!ways.iter().any(|way| way.exists()));
        assert!(!s.prefs.auto_unlock && !s.prefs.bio_enabled);
        assert!(crate::cmd::security::attempt_auto_unlock(&mut s).is_none());
    }

    #[tokio::test]
    async fn after_a_password_mistyped_here_the_right_one_opens_the_vault() {
        let key = device_key_or_create();
        let made = create_account_with_username_bound("alice", MISTYPED, key.as_ref());
        let (mut account, _) = made.unwrap();
        seal_under(&mut account, MISTYPED, RIGHT).unwrap();
        let vault = account.reseal().unwrap();
        assert!(unlock_bound(RIGHT, device_key().as_ref(), &vault).is_ok());
        assert!(unlock_bound(MISTYPED, device_key().as_ref(), &vault).is_err());
    }
}
