use client_core::GroupRecord;

use crate::{Client, GroupCoordinator, History, Session};

#[allow(clippy::too_many_arguments)]
pub(super) fn valid_offer_shape(
    ids: &[&str],
    call_id: &str,
    key_b64: &str,
    created_at: u64,
    ring_expires_at: u64,
    expires_at: u64,
    now: u64,
) -> bool {
    ids.iter()
        .all(|id| client_core::callstate::valid_call_id(id))
        && client_core::call::CallTicket::valid(call_id, key_b64)
        && client_core::callstate::valid_offer_deadline(created_at, ring_expires_at)
        && client_core::callstate::valid_signal_deadline(created_at, expires_at)
        && client_core::callstate::valid_control_expiry(expires_at, now)
        && ring_expires_at <= expires_at
}

/// Bind an encrypted device-id claim to the ratchet-authenticated sender key and the
/// locally pinned, KT-verified roster. A never-linked account has only primary device
/// `"0"`; linked IDs are never accepted without a roster entry.
pub(super) fn verified_sender_device(
    history: &History,
    username: &str,
    sender_identity_key: &str,
    device_id: &str,
) -> bool {
    if username.is_empty() || !client_core::callstate::valid_device_id(device_id) {
        return false;
    }
    match history.pinned_roster(username) {
        Some(roster) => roster.devices.iter().any(|device| {
            device.device_id == device_id && device.identity_key == sender_identity_key
        }),
        None => {
            device_id == client_core::PRIMARY_DEVICE_ID
                && history.attribute_device(sender_identity_key) == sender_identity_key
        }
    }
}

pub(super) fn verified_sender_route(
    client: &Client,
    history: &History,
    username: &str,
    identity_key: &str,
    device_id: &str,
    reply_to_mailbox: &str,
) -> bool {
    verified_sender_device(history, username, identity_key, device_id)
        && client.device_mailbox(username, device_id).ok().as_deref() == Some(reply_to_mailbox)
}

pub(super) fn same_peer(history: &History, left_device_key: &str, right_device_key: &str) -> bool {
    history.attribute_device(left_device_key) == history.attribute_device(right_device_key)
}

/// Is `key`, which sent this over its own session, the device `device_id` of a member of `group`?
/// Whatever name it gives itself: the group's list may have another one for it.
pub(super) fn verified_member_device(
    history: &History,
    group: &GroupRecord,
    key: &str,
    device_id: &str,
) -> bool {
    client_core::callstate::valid_device_id(device_id)
        && history.member_speaking(group, key).is_some_and(|member| {
            let name = history.member_device(group, member, "", key, device_id);
            name.is_some()
        })
}

/// The coordinator a call signal names (`claimed`), as this device knows them: the key says which
/// member it is, and the name counts only if it is known to be, or to have been, theirs. Under
/// one that is, the mailbox has to be the one it leads to; else they are reached under the name
/// known here. Nobody known here: see [`starter_before_us`].
pub(super) fn verified_group_coordinator(
    client: &Client,
    history: &History,
    group_id: &str,
    group: &GroupRecord,
    claimed: &GroupCoordinator,
) -> Option<GroupCoordinator> {
    let (key, device_id) = (&claimed.identity_key, &claimed.device_id);
    if !client_core::callstate::valid_device_id(device_id) {
        return None;
    }
    // (One taken out of the group meanwhile: the call goes by its starter until it ends. It names
    // the call, no more: whoever says something in it has to be a member.)
    let gone;
    let group = match history.member_speaking(group, key) {
        Some(_) => group,
        None => {
            gone = history.gone_from_group(group_id);
            &gone
        }
    };
    let member = history.member_speaking(group, key)?;
    let username = history.member_device(group, member, &claimed.username, key, device_id)?;
    let reply_to_mailbox = client.device_mailbox(&username, device_id).ok()?;
    if username == claimed.username && reply_to_mailbox != claimed.reply_to_mailbox {
        return None;
    }
    Some(GroupCoordinator {
        username,
        reply_to_mailbox,
        ..claimed.clone()
    })
}

/// Whoever started a call that runs, named by a member who is in it, and unknown here: they were
/// taken out of the group before we came into it, and the call goes by its starter until it ends.
/// It is the call's name and nothing else: what they say themselves counts for nothing, as for
/// anybody outside the group. (The mailbox is handed on to the others as it is, so it has to be
/// the one the name leads to.)
pub(super) fn starter_before_us(
    client: &Client,
    history: &History,
    claimed: &GroupCoordinator,
) -> Option<GroupCoordinator> {
    let (key, device_id) = (&claimed.identity_key, &claimed.device_id);
    let named = !key.is_empty() && client_core::callstate::valid_device_id(device_id);
    if !named || history.is_own_device(key) {
        return None;
    }
    let mailbox = client.device_mailbox(&claimed.username, device_id).ok()?;
    (mailbox == claimed.reply_to_mailbox).then(|| claimed.clone())
}

/// Whether the call `call_instance`, which we are in or know of, goes by `key` on `device_id`.
pub(super) fn call_goes_by(s: &Session, call_instance: &str, key: &str, device_id: &str) -> bool {
    let ours = s.group_call.as_ref();
    let ours = ours.filter(|c| c.call_instance == call_instance);
    let ours = ours.map(|c| &c.coordinator);
    let mut by = ours
        .into_iter()
        .chain(s.group_seen.starter_of(call_instance));
    by.any(|by| by.identity_key == key && by.device_id == device_id)
}

/// The mailbox to answer a member's device at: the one it `stated`, if one of the names known to be
/// theirs leads there, else the one the name known here leads to. `None` if `key` is not the
/// device `device_id` of a member of `group`.
pub(super) fn member_reply_mailbox(
    client: &Client,
    history: &History,
    group: &GroupRecord,
    key: &str,
    device_id: &str,
    stated: &str,
) -> Option<String> {
    let member = history.member_speaking(group, key)?;
    let name = history.member_device(group, member, "", key, device_id)?;
    let of = |name: &str| client.device_mailbox(name, device_id).ok();
    let mut names = history.names_of_member(group, member).into_iter();
    if names.any(|name| of(name).as_deref() == Some(stated)) {
        return Some(stated.to_string());
    }
    of(&name)
}

pub(super) fn verified_group_member(
    history: &History,
    group: &GroupRecord,
    identity_key: &str,
) -> bool {
    history.member_speaking(group, identity_key).is_some()
}

pub(super) fn local_group_coordinator(session: &Session, coordinator: &GroupCoordinator) -> bool {
    session.account.as_ref().is_some_and(|account| {
        coordinator.identity_key == account.ratchet_ref().identity_key()
            && coordinator.device_id == session.history.self_device_id()
    })
}

/// What the member of `group_id` with the device key `key` is called in its calls: the name the
/// group shows them under, by whichever of their devices, their account's key or the one that won
/// their account's answer. Everything a call keeps by name goes by this one, and it stays the
/// same for as long as the call runs (`group_list::follow_calls`): a member is not somebody else
/// for having changed their username, nor for giving another one with an offer.
///
/// Somebody the group does not list (any more) has the name they have as a contact, or in another
/// group. Naming only: what a member may do is checked against the group's members
/// (`verified_group_member`).
pub(crate) fn member_username(history: &History, group_id: &str, key: &str) -> Option<String> {
    let group = history.group(group_id);
    let member = group.and_then(|group| history.member_speaking(group, key));
    member
        .map(|member| member.username.clone())
        .or_else(|| history.username_for_peer(key))
        .or_else(|| {
            let account = history.attribute_device(key);
            (account != key)
                .then(|| history.username_for_peer(&account))
                .flatten()
        })
        .or_else(|| history.group_member_username(key))
}
