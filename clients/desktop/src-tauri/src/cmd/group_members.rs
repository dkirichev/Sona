//! Who is in a group: making one, adding and removing members, handing the admin's part on.
//!
//! Each of these signs a new membership epoch and hands it on ([`super::group_epoch`]). Signing one
//! needs the relay only for a key that is not known here: somebody written to before is added, and
//! anybody is removed, without a network, and everybody hears of it when there is one.

use super::group_epoch::hand_on;
use super::group_news::{change, ours};
use crate::group_list::{member, require_admin};
use crate::*;

/// Create a group with the given contacts (all KT-resolved) and invite them.
/// Returns the group id.
#[tauri::command]
pub async fn create_group(
    state: tauri::State<'_, AppState>,
    name: String,
    members: Vec<String>,
) -> Result<String, String> {
    create_group_inner(&state.inner, name.trim(), &members).await
}

pub(crate) async fn create_group_inner(
    inner: &Arc<Mutex<Session>>,
    name: &str,
    members: &[String],
) -> Result<String, String> {
    if name.is_empty() {
        return Err("group needs a name".into());
    }
    if members.is_empty() {
        return Err("pick at least one member".into());
    }
    let (group, epoch) = {
        let mut s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        let mut contacts = Vec::new();
        for m in members {
            contacts.push(resolve_send_contact(&mut s, &client, m.trim()).await?);
        }
        let account = s.account.as_ref().ok_or("locked")?;
        // We are the admin: the first epoch is signed by us.
        client.new_group(account, name, &contacts)
    };
    change(inner, &group.id, |s| {
        let new = s.history.start_group(&epoch, name, now_secs());
        new.map_err(|e| e.to_string())?;
        // (The line gives it its place in the list of chats, among what is new.)
        s.history
            .record_group_system(&group.id, "You created the group", now_secs());
        Ok(())
    })
    .await?;
    Ok(group.id)
}

/// Add a member to an existing group and tell everyone, them included.
#[tauri::command]
pub async fn add_to_group(
    state: tauri::State<'_, AppState>,
    group_id: String,
    username: String,
) -> Result<(), String> {
    add_to_group_inner(&state.inner, &group_id, username.trim()).await
}

pub(crate) async fn add_to_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    username: &str,
) -> Result<(), String> {
    let contact = {
        let mut s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        ours(&s, group_id)?;
        resolve_send_contact(&mut s, &client, username).await?
    };
    change(inner, group_id, |s| {
        let mut members = ours(s, group_id)?.members.clone();
        if members
            .iter()
            .any(|m| m.identity_key == contact.identity_key)
        {
            return Err("already a member".into());
        }
        members.push(GroupMember {
            username: contact.username.clone(),
            identity_key: contact.identity_key.clone(),
        });
        new_members(s, group_id, &members)
    })
    .await
}

/// `members` is who is in the group from now on (admin only). (The history says in the thread whom
/// that adds and removes, as at every member: `came_went`.)
fn new_members(s: &mut Session, group_id: &str, members: &[GroupMember]) -> Result<(), String> {
    let client = s.client.clone().ok_or("not configured")?;
    let admin = s.history.group_admin(group_id);
    let admin = admin.ok_or("group has no admin")?;
    require_admin(s, group_id)?;
    let account = s.account.as_ref().ok_or("locked")?;
    // (Under the names the last list has: one that changed since goes into a list of its own, once
    // key transparency has confirmed it. See `group_list`.)
    let members = s.history.as_signed(group_id, members);
    let epoch = client
        .group_membership_epoch(account, admin, group_id, &members)
        .map_err(|e| e.to_string())?;
    hand_on(s, &epoch, None)
}

/// The list of `group_id` that is about to be told was signed before it was read here that somebody
/// in it has left: sign the one without them, and it goes right behind that one. Whoever left is told
/// of neither, so for them nothing changes, and nobody else takes them back in. (If the key that
/// signs is not here any more, because the group was handed on meanwhile, whoever has it now can
/// take them off.)
pub(super) fn without_who_left(s: &mut Session, group_id: &str) {
    follow_our_leave(s, group_id);
    if !s.history.list_has_who_left(group_id) || require_admin(s, group_id).is_err() {
        return;
    }
    let members = s.history.group(group_id).map(|g| g.members.clone());
    if let Err(e) = new_members(s, group_id, &members.unwrap_or_default()) {
        crate::diag!("[groups] a list without who left could not be signed: {e}");
    }
}

/// The same after we left the group ourselves, before anybody had that list: nobody else can sign
/// one more, and the key that does is still here.
fn follow_our_leave(s: &mut Session, group_id: &str) {
    let Some((admin, members)) = s.history.list_to_follow(group_id) else {
        return;
    };
    let (Some(client), Some(account)) = (s.client.clone(), s.account.as_ref()) else {
        return;
    };
    if account.ratchet_ref().signing_key() != admin.admin_key {
        return;
    }
    match client.group_membership_epoch(account, &admin, group_id, &members) {
        Ok(epoch) => {
            s.history.follow_list(&epoch, now_secs());
        }
        Err(e) => crate::diag!("[groups] a list behind our last could not be signed: {e}"),
    }
}

/// Remove a member from a group for everyone: the one with the key `key`, else the first who goes
/// by `username`. Whoever is removed hears of it as everybody does (their client marks the group
/// left).
#[tauri::command]
pub async fn remove_group_member(
    state: tauri::State<'_, AppState>,
    group_id: String,
    username: String,
    key: Option<String>,
) -> Result<(), String> {
    remove(&state.inner, &group_id, username.trim(), key.as_deref()).await
}

#[cfg(test)]
pub(crate) async fn remove_group_member_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    username: &str,
) -> Result<(), String> {
    remove(inner, group_id, username, None).await
}

async fn remove(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    username: &str,
    key: Option<&str>,
) -> Result<(), String> {
    change(inner, group_id, |s| {
        let g = ours(s, group_id)?;
        let member = member(g, username, key)?;
        let my_key = s.account.as_ref().map(|a| a.ratchet_ref().identity_key());
        if my_key.as_ref() == Some(&member.identity_key) || s.history.is_ours(&member.identity_key)
        {
            return Err("use Leave group to remove yourself".into());
        }
        // (By their key: whatever else is listed under it goes too.)
        let mut left = g.members.clone();
        left.retain(|m| m.identity_key != member.identity_key);
        new_members(s, group_id, &left)
    })
    .await
}

/// Transfer the admin role of a group to a current member (admin-only). Signs an admin-transfer
/// epoch (by us, the outgoing admin; the new admin's account key is KT-verified, so this one asks
/// the relay). After this, only the new admin can change membership.
#[tauri::command]
pub async fn transfer_group_admin(
    state: tauri::State<'_, AppState>,
    group_id: String,
    username: String,
    key: Option<String>,
) -> Result<(), String> {
    transfer_group_admin_inner(&state.inner, &group_id, username.trim(), key.as_deref()).await
}

pub(crate) async fn transfer_group_admin_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    username: &str,
    key: Option<&str>,
) -> Result<(), String> {
    let epoch = {
        let mut s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        let g = ours(&s, group_id)?;
        let admin = g
            .admin
            .clone()
            .ok_or("this is a legacy group without an admin")?;
        let new_admin = member(g, username, key)?;
        require_admin(&s, group_id)?;
        // (Named with the key they have now: the group may know them by one before it.)
        let signed = s.history.as_signed(group_id, &g.members);
        let (members, new_admin) = s.history.with_present_key(&signed, &new_admin);
        let account = s.account.as_mut().ok_or("locked")?;
        let epoch = client.group_transfer_epoch(account, &admin, group_id, &members, &new_admin);
        epoch.await.map_err(|e| e.to_string())?
    };
    let line = format!("You made {username} the admin");
    change(inner, group_id, |s| hand_on(s, &epoch, Some(&line))).await
}
