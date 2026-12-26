//! Changing the username.
//!
//! Full ceremony, then: unlink the other devices, publish a fresh KT claim + registration under the
//! new name (the relay's first-come rule rejects taken names), record the old name (its mailbox
//! keeps being drained), tell every contact over the existing E2E sessions so their address books
//! follow, and give the old name up.
//!
//! That is up to a dozen requests, and everything else in the app needs the session: so it is
//! released while the relay is asked, as elsewhere ([`super::off_lock`]). What is signed is signed
//! with the session held, and nothing about the account changes here before the relay has the new
//! name. If the session is not the one it was by then (locked, another relay), the name is claimed
//! and not taken: it is ours, and the next try takes it.

use client_core::history::MAX_RENAMES_PER_WEEK;
use client_core::multidevice::renaming::{release_of, NameClaim};
use tokio::sync::MutexGuard;

use super::off_lock::Snapshot;
use super::security::ceremony_gate;
use crate::*;

/// One at a time in this process: what the second finds is what the first left.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tauri::command]
pub async fn change_username(
    state: tauri::State<'_, AppState>,
    current_password: String,
    pin: String,
    new_username: String,
    confirm_unlink: bool,
) -> Result<String, String> {
    let _only = ONE_AT_A_TIME.lock().await;
    let snap = {
        let mut s = state.inner.lock().await;
        s.account.as_ref().ok_or("locked")?;
        ceremony_gate(&mut s, &current_password, &pin)?;
        Snapshot::take(&s)?
    };
    rename(&state.inner, &snap, new_username.trim(), confirm_unlink).await
}

/// What has to be so, before the relay is asked anything and again once it has answered.
fn may_rename(s: &Session) -> Result<(), String> {
    // Product limit: at most MAX_RENAMES_PER_WEEK changes per rolling week (the relay
    // additionally backstops the release side per signing key).
    let (used, next_free) = s.history.renames_in_window(now_secs());
    if used >= MAX_RENAMES_PER_WEEK {
        let wait = next_free
            .map(|t| t.saturating_sub(now_secs()))
            .unwrap_or(0)
            .max(1);
        return Err(format!(
            "username-change limit reached ({MAX_RENAMES_PER_WEEK} per week) — next change \
             possible in ~{}",
            human_duration(wait)
        ));
    }
    // Renaming is a single-device ceremony: device rosters and device mailboxes are
    // derived from the username hash, and linked devices cannot re-sign their roster
    // records for the new hash from here. Non-primary devices are refused outright;
    // linked devices are unlinked first — but only with the user's explicit,
    // count-aware confirmation from the UI dialog.
    if !s.history.is_primary_device() {
        return Err("only the primary device can change the username".into());
    }
    // A primary transfer in flight means the primary role itself is moving — renaming
    // under it invites split-brain. Finish (or let it lapse) first.
    if s.history.pending_demotion().is_some() || s.history.pending_promotion().is_some() {
        return Err("the primary role is being transferred: finish that first".into());
    }
    Ok(())
}

/// The session, if it still is the one `snap` was taken of.
async fn again<'a>(
    inner: &'a Arc<Mutex<Session>>,
    snap: &Snapshot,
) -> Result<MutexGuard<'a, Session>, String> {
    let s = inner.lock().await;
    snap.holds(&s)?;
    Ok(s)
}

/// The ceremony, once it is known that it is the user who asks for it.
pub(crate) async fn rename(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    new_username: &str,
    confirm_unlink: bool,
) -> Result<String, String> {
    let client = &snap.client;
    let old_username = {
        let s = again(inner, snap).await?;
        may_rename(&s)?;
        let account = s.account.as_ref().ok_or("locked")?;
        Account::checked_username(new_username).map_err(|e| e.to_string())?;
        account.account_id().to_string()
    };
    if new_username == old_username {
        return Err("that is already your username".into());
    }
    unlink_others(inner, snap, &old_username, confirm_unlink).await?;

    // Registration appends the KT claim for the new name; a taken name (or any relay
    // refusal) fails the whole ceremony, and nothing has changed here.
    let refused = |e: client_core::ClientError| format!("could not claim that username: {e}");
    let (mut claim, devices) = {
        let mut s = again(inner, snap).await?;
        let account = s.account.as_mut().ok_or("locked")?;
        let claim = NameClaim::new(account, new_username);
        // (The relay hands out the keys that go along.)
        s.persist()?;
        (claim, s.history.self_roster_seq())
    };
    if let Some(current) = client.claim_name(&claim).await.map_err(refused)? {
        {
            let s = again(inner, snap).await?;
            let account = s.account.as_ref().ok_or("locked")?;
            claim.behind(account, current).map_err(refused)?;
        }
        client.claim_name(&claim).await.map_err(refused)?;
    }

    // Point of no return: new name registered. On record first, with what the contacts are told.
    let (failed, saved) = {
        let mut s = again(inner, snap).await?;
        may_rename(&s)?;
        if s.history.self_roster_seq() != devices {
            return Err("your devices changed in the meantime: try again".into());
        }
        let failed = take(&mut s, client, &old_username, new_username)?;
        let saved = s.persist();
        // Re-subscribe: main loop moves to the new hash; the old name joins the alias drains.
        spawn_subscriber(inner, &mut s);
        // The groups we are the admin of list us by it from now on.
        crate::group_list::kick(inner, client, &mut s);
        (failed, saved)
    };
    // (On the disk we go by the old one: it is not given up.)
    saved?;
    let mut notes = Vec::new();
    if failed > 0 {
        notes.push(format!(
            "{failed} contact(s) could not be told, and see the new name with your next message"
        ));
    }
    if release(inner, snap, &old_username).await.is_err() {
        notes.push(format!(
            "'{old_username}' could not be released and stays reserved to you"
        ));
    }
    if notes.is_empty() {
        Ok(new_username.to_string())
    } else {
        Ok(format!("{new_username} ({})", notes.join("; ")))
    }
}

/// Unlink every other device of ours, if `confirmed`; else say how many there are.
async fn unlink_others(
    inner: &Arc<Mutex<Session>>,
    snap: &Snapshot,
    username: &str,
    confirmed: bool,
) -> Result<(), String> {
    let client = &snap.client;
    let asked = || async {
        let (me, update) = client
            .fetch_account_devices(username)
            .await
            .map_err(|e| e.to_string())?;
        let mut s = again(inner, snap).await?;
        s.history
            .apply_resolved(username, &me, &update)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((me, s))
    };
    let linked: Vec<String> = {
        let (me, s) = asked().await?;
        let others = me.devices.iter();
        let others = others.filter(|d| d.device_id != client_core::PRIMARY_DEVICE_ID);
        let linked: Vec<String> = others.clone().map(|d| d.device_id.clone()).collect();
        if linked.is_empty() {
            return Ok(());
        }
        if !confirmed {
            // Structured refusal the UI turns into an "are you sure" dialog: how many, and
            // the groups whose members only one of them can change.
            let run = others.flat_map(|d| s.history.groups_run_by(&d.identity_key));
            let run = run.collect::<Vec<_>>().join(", ");
            return Err(format!("confirm_unlink:{}:{run}", linked.len()));
        }
        linked
    };
    // Confirmed: revoke every linked device (each gets kicked onto the relink
    // screen), then re-verify the roster really is primary-only before the
    // point of no return.
    for (n, device_id) in linked.iter().enumerate() {
        // (Everybody is told once, of the last list.)
        let last = n + 1 == linked.len();
        let unlinked = super::devices::take_off(inner, device_id, last).await;
        unlinked.map_err(|e| format!("could not unlink device: {e}"))?;
    }
    let (me, _s) = asked().await?;
    if me.devices.len() > 1 {
        return Err("a device is still linked: try again".into());
    }
    Ok(())
}

/// The relay has `new` as ours: go by it from now on, and put down for everybody who knows us that
/// we do. How many could not be told.
fn take(s: &mut Session, client: &Client, old: &str, new: &str) -> Result<usize, String> {
    // Contacts to notify (skip blocked), and the members of our groups, contacts or not: the
    // group shows them by it.
    let mut notify = super::lists::contacts_to_tell(s);
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    account.rename(new).map_err(|e| e.to_string())?;
    sess.history.note_own_rename(old, new);
    sess.history.note_own_name(new);
    sess.history.note_rename_time(now_secs());
    notify.extend(sess.history.members_to_tell());
    notify.sort_by(|a, b| a.1.cmp(&b.1));
    notify.dedup_by(|a, b| a.1 == b.1);
    let mut failed = 0usize;
    for (username, key) in &notify {
        if !account.ratchet_ref().has_session(key) {
            continue; // they'll learn the new name from the next message's `from` field
        }
        let contact = contact_for(username, key);
        // (Nor is there room for everybody of a very long list in the outbox.)
        let told = (sess.history.outbox_has_room())
            .then(|| client.seal_rename(account, &sess.history, &contact, new));
        match told {
            Some(Ok(copies)) => sess.history.outbox_push_to(key, copies),
            _ => failed += 1,
        }
    }
    Ok(failed)
}

/// Give the old name up. Its mailbox stays ours (same keys) and keeps draining; the release starts
/// the 7-day clock after which the old name becomes claimable by anyone (we can take it back any
/// time before that).
async fn release(inner: &Arc<Mutex<Session>>, snap: &Snapshot, name: &str) -> Result<(), String> {
    let current = snap.client.name_entry(name).await;
    let current = current.map_err(|e| e.to_string())?;
    let release = {
        let s = again(inner, snap).await?;
        let account = s.account.as_ref().ok_or("locked")?;
        release_of(account, current).map_err(|e| e.to_string())?
    };
    let Some(release) = release else {
        return Ok(());
    };
    let posted = snap.client.give_up_name(&release).await;
    posted.map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "rename_tests.rs"]
mod tests;
