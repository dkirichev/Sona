use client_core::multidevice::{Listed, NextList};

use super::off_lock::Snapshot;
use crate::*;

/// Self-audit: confirm the KT log still binds our username to our real keys (catches a
/// rogue entry published under our name). Returns a short verdict string for the UI.
#[tauri::command]
pub async fn audit_own_key(state: tauri::State<'_, AppState>) -> Result<String, String> {
    let (snap, me) = to_audit(&*state.inner.lock().await)?;
    let entry = snap.client.own_entry_to_audit(&me).await;
    let entry = entry.map_err(|e| e.to_string())?;
    let s = state.inner.lock().await;
    snap.holds(&s)?;
    let account = s.account.as_ref().ok_or("locked")?;
    use client_core::AuditOutcome;
    let verdict = match Client::judge_own_entry(account, &s.history, entry) {
        AuditOutcome::Ok => "ok".into(),
        AuditOutcome::RogueKey {
            published_identity_key,
        } => format!("rogue:{published_identity_key}"),
        AuditOutcome::NotRegistered => "not_registered".into(),
    };
    Ok(verdict)
}

/// (Primary) Check a scanned link request's hardware attestation, if it carries one.
/// Fetches the sealed chain from the relay and verifies it against the pinned Google
/// attestation roots + this request's challenge binding. Advisory UI input for the
/// authorize dialog — never called on the authorize path itself, so a slow relay fetch
/// can't block the ceremony.
#[tauri::command]
pub async fn attest_verdict(
    state: tauri::State<'_, AppState>,
    link_request: String,
) -> Result<AttestView, String> {
    use client_core::attest::{BootState, SecurityLevel};
    let req: LinkRequest = serde_json::from_str(link_request.trim())
        .map_err(|_| "unreadable link code".to_string())?;
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    let chain = match client.fetch_link_attestation(&req).await {
        Ok(None) => {
            return Ok(AttestView {
                status: "absent".into(),
                detail: String::new(),
            })
        }
        Ok(Some(chain)) => chain,
        Err(e) => {
            return Ok(AttestView {
                status: "unavailable".into(),
                detail: e.to_string(),
            })
        }
    };
    match client_core::Client::verify_link_attestation(&req, &chain) {
        Ok(a) => {
            let hw = match a.security_level {
                SecurityLevel::StrongBox => "secure element (StrongBox)",
                _ => "trusted environment (TEE)",
            };
            let boot = match (a.boot_state, a.device_locked) {
                (Some(BootState::Verified), _) => ", stock OS verified boot",
                (Some(BootState::SelfSigned), Some(true)) => ", locked bootloader (custom OS)",
                (Some(BootState::SelfSigned), _) => ", custom OS",
                (Some(BootState::Unverified), _) => ", UNLOCKED bootloader",
                (Some(BootState::Failed), _) => ", boot verification FAILED",
                (None, _) => "",
            };
            Ok(AttestView {
                status: "verified".into(),
                detail: format!("{hw}{boot}"),
            })
        }
        Err(e) => Ok(AttestView {
            status: "failed".into(),
            detail: e.to_string(),
        }),
    }
}

/// (Primary device, unlocked) Approve a scanned link request: list the new device, and have its
/// chats sent to it. Returns once it is listed; the chats go beside everything else
/// (`cmd::handover`), and after a kill or without a network later. After an error the same code
/// can be approved again. Returns the new roster epoch.
#[tauri::command]
pub async fn authorize_device(
    state: tauri::State<'_, AppState>,
    link_request: String,
    account_password: String,
) -> Result<u64, String> {
    let req: LinkRequest = serde_json::from_str(link_request.trim())
        .map_err(|_| "unreadable link code".to_string())?;
    approve(&state.inner, &req, &account_password).await
}

/// The next list of our devices, published: made by `make` from what is listed now. The relay is
/// asked with the session free.
async fn publish_list(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    req: Option<&LinkRequest>,
    make: impl Fn(&Account, &History, Listed) -> client_core::Result<NextList>,
) -> Result<NextList, String> {
    let mut again = 3;
    loop {
        let hash = {
            let s = inner.lock().await;
            snap.holds(&s)?;
            let account = s.account.as_ref().ok_or("locked")?;
            account.identity_hash().as_str().to_string()
        };
        let listed = snap.client.listed(&hash, req).await;
        let listed = listed.map_err(|e| e.to_string())?;
        let mut next = {
            let s = inner.lock().await;
            snap.holds(&s)?;
            let account = s.account.as_ref().ok_or("locked")?;
            make(account, &s.history, listed).map_err(|e| e.to_string())?
        };
        match snap.client.publish_list(&mut next).await {
            Ok(()) => return Ok(next),
            // Another list got there first: two devices approved at once.
            Err(client_core::ClientError::Status(409)) if again > 0 => again -= 1,
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub(crate) async fn approve(
    inner: &Arc<Mutex<Session>>,
    req: &LinkRequest,
    password: &str,
) -> Result<u64, String> {
    let snap = {
        let s = inner.lock().await;
        // Re-verify the account password opens the vault before authorizing (the ceremony gate).
        password_opens_vault(&s, password)?;
        Snapshot::take(&s)?
    };
    let client = snap.client.clone();
    let make = |us: &Account, known: &History, listed| client.with_device(us, known, listed, req);
    let mut next = publish_list(inner, &snap, Some(req), make).await?;
    let mut s = inner.lock().await;
    snap.holds(&s)?;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    let seq = client.adopt_list(account, &mut sess.history, &next);
    if let Some(bundle) = &next.bundle {
        // Before its chats are put together: what comes in later is passed on to it.
        Client::know_linked(account, &sess.history, bundle);
    }
    let device = &req.record.identity_key;
    if req.takes_parts() {
        let started = sess.history.start_handover(account, req, password);
        started.map_err(|e| e.to_string())?;
    } else {
        sess.history.expect_linked(device, now_secs());
    }
    if let Some(keys) = next.keys.take() {
        sess.history.keys_to_stock(device, keys);
    }
    crate::cmd::unlock_steps::remember_multi_device(&mut s, true);
    // (With the chats, which are put together from here on.)
    let tells = super::own::from_before(&mut s);
    s.persist()?;
    if tells {
        super::own::tell(inner);
    }
    if req.takes_parts() {
        super::handover::kick(inner, &mut s);
        return Ok(seq);
    }
    // A new device older than 0.1.76: everything in one piece, while this waits, and with the
    // password at hand. Not with the session held.
    let account = s.account.as_ref().ok_or("locked")?;
    let whole = client.whole_piece(account, &s.history, req, password);
    drop(s);
    let whole = whole.map_err(|e| e.to_string())?;
    let out = client.put_whole(whole).await;
    snap.holds(&*inner.lock().await)?;
    out.map_err(|e| e.to_string())?;
    Ok(seq)
}

/// (Primary device) Give a linked device its chats again, after its request and the account
/// password here. The `sender_key` must be one of our own devices (checked here before anything
/// is sealed). `parts`: it takes them in parts.
#[tauri::command]
pub async fn fulfill_resync_cmd(
    state: tauri::State<'_, AppState>,
    sender_key: String,
    provisioning_id: String,
    link_secret_b64: String,
    account_password: String,
    parts: Option<bool>,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    password_opens_vault(&s, &account_password)?;
    if !s.history.is_own_device(&sender_key) {
        return Err("re-export request is not from one of your devices".into());
    }
    if parts == Some(true) {
        s.history
            .answer_handover(
                &sender_key,
                &provisioning_id,
                &link_secret_b64,
                &account_password,
            )
            .map_err(|e| e.to_string())?;
        s.persist()?;
        super::handover::kick(&state.inner, &mut s);
        return Ok(());
    }
    client
        .fulfill_resync(
            &s.history,
            &provisioning_id,
            &link_secret_b64,
            &account_password,
        )
        .await
        .map_err(|e| e.to_string())
}

/// List this account's devices (from the locally pinned roster). Empty ⇒ single-device.
#[tauri::command]
pub async fn list_devices(state: tauri::State<'_, AppState>) -> Result<Vec<DeviceView>, String> {
    let s = state.inner.lock().await;
    let account = s.account.as_ref().ok_or("locked")?;
    let this = s.history.self_device_id();
    let Some(pin) = s.history.pinned_roster(account.account_id()) else {
        return Ok(Vec::new());
    };
    Ok(pin
        .devices
        .iter()
        .map(|d| DeviceView {
            device_id: d.device_id.clone(),
            is_this_device: d.device_id == this,
            is_primary: d.device_id == "0",
            runs: s.history.groups_run_by(&d.identity_key).join(", "),
            state: super::handover::state_of(&s.history, &d.identity_key),
        })
        .collect())
}

/// (Primary device) Revoke a linked device: publish a roster epoch without it. Returns the
/// new epoch.
#[tauri::command]
pub async fn revoke_device(
    state: tauri::State<'_, AppState>,
    device_id: String,
) -> Result<u64, String> {
    revoke(&state.inner, device_id.trim()).await
}

pub(crate) async fn revoke(inner: &Arc<Mutex<Session>>, device_id: &str) -> Result<u64, String> {
    take_off(inner, device_id, true).await
}

/// The same, and with `tell` everybody who knows us hears that there is another list.
pub(crate) async fn take_off(
    inner: &Arc<Mutex<Session>>,
    device_id: &str,
    tell: bool,
) -> Result<u64, String> {
    let snap = Snapshot::take(&*inner.lock().await)?;
    let client = snap.client.clone();
    let make =
        |us: &Account, known: &History, listed| client.without_device(us, known, listed, device_id);
    let next = publish_list(inner, &snap, None, make).await?;
    let mut s = inner.lock().await;
    snap.holds(&s)?;
    let sess = &mut *s;
    let account = sess.account.as_ref().ok_or("locked")?;
    let seq = client.adopt_list(account, &mut sess.history, &next);
    s.history.hand_only_to_ours();
    if tell {
        super::lists::tell_everybody(&mut s, &client, seq);
    }
    s.persist()?;
    super::own::tell(inner); // (our other devices, that it is none of ours any more)
    drop(s);
    spawn_outbox_drain(inner.clone(), client, 0);
    Ok(seq)
}

/// Self-audit our own account's device roster for a device we never enrolled (a rogue
/// enrollment). Returns "single_device", "ok:N", or "rogue:id1,id2".
#[tauri::command]
pub async fn audit_devices(state: tauri::State<'_, AppState>) -> Result<String, String> {
    audit_list(&state.inner).await
}

/// What the relay is asked about for a look at our own account: with the session released, for this
/// is done whenever the settings open.
fn to_audit(s: &Session) -> Result<(Snapshot, String), String> {
    let account = s.account.as_ref().ok_or("locked")?;
    let me = account.identity_hash().as_str().to_string();
    Ok((Snapshot::take(s)?, me))
}

pub(crate) async fn audit_list(inner: &Arc<Mutex<Session>>) -> Result<String, String> {
    loop {
        let (snap, me, ours) = {
            let s = inner.lock().await;
            let (snap, me) = to_audit(&s)?;
            (snap, me, number_of_our_list(&s))
        };
        let listed = snap.client.own_list_to_audit(&me).await;
        let listed = listed.map_err(|e| e.to_string())?;
        let s = inner.lock().await;
        snap.holds(&s)?;
        // (A device was linked or unlinked meanwhile: what the relay said is of before.)
        if number_of_our_list(&s) == ours {
            let account = s.account.as_ref().ok_or("locked")?;
            let found = Client::judge_own_list(account.account_id(), &s.history, listed);
            return Ok(in_words(found));
        }
    }
}

fn number_of_our_list(s: &Session) -> Option<u64> {
    let me = s.account.as_ref()?.account_id();
    s.history.pinned_roster(me).map(|r| r.seq)
}

fn in_words(found: RosterAudit) -> String {
    match found {
        RosterAudit::SingleDevice => "single_device".into(),
        RosterAudit::Ok { devices, .. } => format!("ok:{devices}"),
        RosterAudit::UnknownDevices {
            unknown_device_ids, ..
        } => format!("rogue:{}", unknown_device_ids.join(",")),
    }
}

/// (Primary device) Offer primary ownership to a linked device. Gated on the account
/// password (the same ceremony as authorizing a device). The transfer completes only
/// when the target accepts with ITS password; until then this device stays the primary.
#[tauri::command]
pub async fn transfer_primary(
    state: tauri::State<'_, AppState>,
    device_id: String,
    account_password: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    password_opens_vault(&s, &account_password)?;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    client
        .offer_primary_transfer(account, &mut sess.history, device_id.trim())
        .await
        .map_err(|e| e.to_string())?;
    s.persist()?;
    Ok(())
}

/// (Linked device) Accept the pending primary-transfer offer: publish the rotation +
/// the new roster, become the primary, and re-subscribe on the account mailbox. Gated on
/// the account password. On failure the offer is kept so the user can retry.
#[tauri::command]
pub async fn accept_primary_cmd(
    state: tauri::State<'_, AppState>,
    account_password: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    password_opens_vault(&s, &account_password)?;
    let pending = s
        .history
        .pending_promotion()
        .cloned()
        .ok_or("no primary transfer is pending on this device")?;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    // The pending offer stays in history on failure, so the user can retry (the accept
    // is idempotent across partial completion).
    client
        .accept_primary_transfer(account, &mut sess.history, &pending.entry, &pending.demoted)
        .await
        .map_err(|e| e.to_string())?;
    s.history.clear_pending_promotion();
    s.persist()?;
    // This device now owns the account mailbox — switch the delivery loop over.
    spawn_subscriber(&state.inner, &mut s);
    Ok(())
}

/// (Old primary) Poll whether an offered primary transfer completed; if so, demote this
/// device to its linked identity and re-subscribe on its device mailbox. Returns
/// "none" (it is no primary with other devices), "primary" (it is, and offered nothing),
/// "pending", or "demoted".
#[tauri::command]
pub async fn check_transfer_cmd(state: tauri::State<'_, AppState>) -> Result<String, String> {
    check_transfer(&state.inner).await
}

pub(crate) async fn check_transfer(inner: &Arc<Mutex<Session>>) -> Result<String, String> {
    // The page asks this after every unlock, and polls it while an offer is out.
    let (snap, username, hash, my_key) = {
        let s = inner.lock().await;
        // A recorded pending transfer polls. Beyond that, any multi-device primary
        // reconciles against the KT log — a crash that lost the pending marker after the
        // offer went out must not leave a device that thinks it is primary while the
        // binding (and the account mailbox) already moved. Single-device accounts
        // (no roster ever published) skip the network entirely.
        let multi_device_primary =
            s.history.is_primary_device() && s.history.self_roster_seq().is_some();
        if s.history.pending_demotion().is_none() && !multi_device_primary {
            return Ok("none".into());
        }
        let snap = Snapshot::take(&s)?;
        let account = s.account.as_ref().ok_or("locked")?;
        (
            snap,
            account.account_id().to_string(),
            account.identity_hash().as_str().to_string(),
            account.ratchet_ref().identity_key(),
        )
    };
    // Whether the binding is still ours — the answer nearly always — is asked of the relay
    // with the session lock released (`off_lock`).
    let still_primary = snap
        .client
        .still_bound_to(&hash, &my_key)
        .await
        .map_err(|e| e.to_string())?;
    let mut s = inner.lock().await;
    snap.holds(&s)?;
    if still_primary {
        Client::drop_stale_demotion(&mut s.history, &username);
        let offered = s.history.pending_demotion().is_some();
        return Ok(if offered { "pending" } else { "primary" }.into());
    }
    // The binding moved (once, at the end of a transfer, with the relay just heard from):
    // the demotion itself, under the lock as before.
    let client = snap.client.clone();
    let sess = &mut *s;
    let account = sess.account.as_ref().ok_or("locked")?;
    let demoted = client
        .finish_primary_demotion(account, &mut sess.history)
        .await
        .map_err(|e| e.to_string())?;
    if !demoted {
        return Ok("pending".into());
    }
    // Stock our new device mailbox with one-time keys right away (best-effort; the
    // unlock path also does this) so peers can start sessions without waiting.
    {
        let sess = &mut *s;
        if let Some(account) = sess.account.as_mut() {
            let username = account.account_id().to_string();
            let device_id = sess.history.self_device_id();
            let _ = client
                .replenish_device_keys(account, &username, &device_id, 20)
                .await;
        }
    }
    s.persist()?;
    spawn_subscriber(inner, &mut s);
    // The groups we are the admin of go over to the device that is the primary now.
    crate::group_list::kick(inner, &client, &mut s);
    Ok("demoted".into())
}

/// Nudge the UI to reload from local history (pull-to-refresh). Live delivery is push-based
/// via the subscription, so this is just a manual repaint.
#[tauri::command]
pub async fn poll_now() -> Result<(), String> {
    eng().emit("sync", ());
    Ok(())
}
