//! One person, several devices: what the user sets, deletes or reads on this one is told to their
//! others, and what they did there is followed here (`client_core::history` `own_settings`).
//!
//! It is written down with the history and told by the notes' task ([`super::notes`]): at once, or
//! whenever the network and the other devices are there.

use client_core::history::{Change, Delivered, OwnSetting};
use client_core::NOTE_TO_SELF_PEER;

use crate::*;

/// Our other devices are to be told something, if there are any. (Once the history is written.)
pub(crate) fn tell(inner: &Arc<Mutex<Session>>) {
    cmd::notes::tell(inner);
}

/// The history is written, and then our other devices are told.
pub(crate) fn save_and_tell(inner: &Arc<Mutex<Session>>, s: &mut Session) -> Result<(), String> {
    s.persist()?;
    tell(inner);
    Ok(())
}

/// The line `label` that a call left in the thread of `convo`: it shows, there on our other devices
/// too. (What was missed rang on them as well, and they say so themselves.)
pub(crate) fn call_ended(s: &mut Session, convo: &str, label: &str) {
    let told = !label.starts_with("📞 Missed") && s.history.tell_of_call(convo, label, now_secs());
    let _ = s.persist();
    if told {
        tell(&eng().session);
    }
    eng().emit("sync", ());
}

/// The user deletes a message of the conversation or group `convo` for themselves: here, and on
/// their other devices.
pub(crate) fn delete_message(s: &mut Session, convo: &str, msg_id: &str) {
    let history = &mut s.history;
    let m = history.group_message(convo, msg_id);
    let m = m.or_else(|| history.message(convo, msg_id));
    // (What this device noted itself, nobody else can name.)
    let theirs = m
        .filter(|m| !m.system)
        .map(|m| m.direction == Direction::Incoming);
    match theirs {
        None => {}
        Some(_) if convo == NOTE_TO_SELF_PEER => {
            history.tell_of_note_change(Change::delete(msg_id));
        }
        Some(theirs) => history.tell_of_deletion(convo, msg_id, theirs),
    }
    match history.group(convo) {
        Some(_) => history.delete_group_message(convo, msg_id),
        None => history.delete_message(convo, msg_id),
    }
}

/// The user compared the safety number of `username`, whose key is `peer`.
pub(crate) fn verified(s: &mut Session, username: &str, peer: &str) {
    s.history.pin_contact(username, peer, true);
    s.history
        .record_system(peer, &format!("You verified {username}"), now_secs());
    s.history.set_here(OwnSetting::Verified {
        of: peer.to_string(),
        on: true,
    });
}

/// A request is turned down, and whoever asked blocked with it perhaps. False: there is none.
pub(crate) fn decline_request(s: &mut Session, key: &str, block: bool) -> bool {
    let mut rows = s.history.pending_requests().into_iter();
    let Some((row, pin)) = rows.find(|(row, _)| row == key) else {
        return false;
    };
    let (name, peer) = (History::display_name(&row, &pin), pin.identity_key);
    let upto = s.history.conversation_upto(&peer, now_secs());
    if !s.history.decline_request(key, block) {
        return false;
    }
    if block {
        s.history.set_here(OwnSetting::Blocked {
            of: peer,
            on: true,
            name: None,
        });
    } else {
        s.history.contact_deleted_here(&name, &peer, upto);
    }
    true
}

/// Whether read receipts are sent, and whether others see us type: on all our devices alike.
pub(crate) fn shows(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    receipts: Option<bool>,
    typing: Option<bool>,
) -> Result<(), String> {
    s.prefs.send_receipts = receipts.unwrap_or(s.prefs.send_receipts);
    s.prefs.send_typing = typing.unwrap_or(s.prefs.send_typing);
    if s.account.is_none() || (receipts, typing) == (None, None) {
        return Ok(());
    }
    if let Some(on) = receipts {
        s.history.set_here(OwnSetting::Receipts { on });
    }
    if let Some(on) = typing {
        s.history.set_here(OwnSetting::Typing { on });
    }
    save_and_tell(inner, s)
}

/// This device is connected and has what waited for it: `came` messages. The first time it is with
/// others beside it, it says what is set here and asks for what they have; and again when it was
/// away so long that it may have missed something.
pub(crate) fn begin(inner: &Arc<Mutex<Session>>, s: &mut Session, came: usize) {
    follow_prefs(s);
    s.history.know_linked(now_secs());
    let missed = s.history.back_again(came, now_secs());
    if let Some(since) = missed {
        // What was written meanwhile, and what is set.
        cmd::handover::ask_since(inner, s, since);
    }
    if !s.multi_device {
        return;
    }
    if from_before(s) || (missed.is_some() && s.history.ask_what_is_set()) {
        tell(inner);
    }
}

/// What was set here before there was another device to tell, or a version that did, goes on record
/// now that there is one: once. True: there is something to tell.
pub(crate) fn from_before(s: &mut Session) -> bool {
    let mut also = Vec::new();
    if !s.prefs.send_receipts {
        also.push(OwnSetting::Receipts { on: false });
    }
    if !s.prefs.send_typing {
        also.push(OwnSetting::Typing { on: false });
    }
    let (on, text) = s.history.request_prefs();
    if (on, text) != History::new().request_prefs() {
        also.push(OwnSetting::Requests { on, text });
    }
    s.history.begin_settings(also)
}

/// What is the person's and not the device's, of what this device keeps beside the history.
fn follow_prefs(s: &mut Session) {
    let (receipts, typing) = s.history.person_shows();
    let (receipts, typing) = (
        receipts.unwrap_or(s.prefs.send_receipts),
        typing.unwrap_or(s.prefs.send_typing),
    );
    if (receipts, typing) != (s.prefs.send_receipts, s.prefs.send_typing) {
        (s.prefs.send_receipts, s.prefs.send_typing) = (receipts, typing);
        let _ = s.save_prefs();
    }
}

/// Something came in: what else is to be done here for what was set on another device. `here`: it is
/// not of what waited while this one was away.
pub(crate) fn follow(inner: &Arc<Mutex<Session>>, s: &mut Session, here: bool) {
    if here {
        s.history.still_here(now_secs());
    }
    crate::call::outcall::follow(inner, s);
    if s.history.note_news_waits() {
        // One of them asked what is set here, and is waiting for it.
        tell(inner);
    }
    cmd::handover::ask_who_answered(inner, s);
    let adopted = s.history.take_adopted();
    if adopted.is_empty() {
        return;
    }
    follow_prefs(s);
    let mut names = false;
    for set in &adopted {
        match set {
            OwnSetting::Blocked { of, on, .. } => {
                let name = s.history.username_for_peer(of).unwrap_or_default();
                cmd::contacts::after_block(inner, s, &name, of, *on);
                names = true;
            }
            OwnSetting::Contact { of, on, .. } => {
                if !on {
                    eng().clear_chat_notif(of);
                }
                names = true;
            }
            OwnSetting::GroupGone { of, .. } => eng().clear_chat_notif(of),
            OwnSetting::Requests { .. } => names = true,
            _ => {}
        }
    }
    if names {
        // Who may ring this device while it is locked is another list now.
        refresh_call_screen(s);
    }
}

/// Messages sent from here have `arrived`: our other devices are told, at once of all there are in
/// a conversation, to be posted when this is on the disk.
pub(crate) fn tell_of_arrivals(
    s: &mut Session,
    client: &Client,
    arrived: Vec<Delivered>,
) -> Vec<client_core::Placed> {
    let mut all: Vec<Delivered> = Vec::new();
    for d in arrived {
        match all.iter_mut().find(|a| a.convo == d.convo) {
            Some(a) => a.ids.extend(d.ids),
            None => all.push(d),
        }
    }
    let Some(account) = s.account.as_mut() else {
        return Vec::new();
    };
    let place = |d: Delivered| {
        let placed = client.place_for_our_others(account, &mut s.history, &d.convo, &d.ids, false);
        placed.ok()
    };
    all.into_iter().filter_map(place).collect()
}

/// `event` was applied: with everything in a conversation read on another device, there is no more
/// to say about it here.
pub(crate) fn read_elsewhere(s: &Session, event: &InboundEvent) {
    let InboundEvent::SelfReadSeen {
        sender_identity_key: device,
        peer_key,
        ..
    } = event
    else {
        return;
    };
    if !s.history.is_own_device(device) {
        return;
    }
    let convo = s.history.attribute_device(peer_key);
    if s.history.unread_count(&convo) == 0 && s.history.group_unread(&convo) == 0 {
        eng().clear_chat_notif(&convo);
    }
}

#[cfg(test)]
#[path = "own_tests.rs"]
mod tests;
