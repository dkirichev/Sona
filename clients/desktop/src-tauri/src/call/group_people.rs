//! The people in a group call, for the page's tiles (`src/js/92-people.js`): who is in it,
//! who is ringing, on their way in or being brought back, how loud this device plays each,
//! and who is speaking.
//!
//! A reading of what the call already knows, for `call_status`: nothing here decides
//! anything, and a member the call knows nothing current about — they did not answer, they
//! declined, they left — is simply not listed. (That somebody *just* left or declined is an
//! event, and the page's to show for a moment.) The page asks after every event that changes
//! who is in the call, and every couple of seconds while somebody is still on their way.

use std::collections::HashSet;

use serde::Serialize;

use crate::*;

/// Where a member stands, as the page words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Standing {
    /// Heard: voice flows between us.
    In,
    /// Their leg dropped and is being brought back.
    Reconnecting,
    /// They answered, or are in the call already, and their voice is not here yet.
    Connecting,
    /// Their devices are ringing, as far as this device knows.
    Ringing,
}

/// One member of the call, us not among them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Person {
    pub(crate) username: String,
    pub(crate) state: Standing,
    /// How loud this device plays them, in percent — the slider's, whatever `silenced` says.
    pub(crate) gain: u32,
    /// Silenced here, by this listener, for this call. (Not their own microphone's mute.)
    pub(crate) silenced: bool,
    pub(crate) speaking: bool,
}

/// The members of `gc` as this device knows them at `now`, by name.
pub(crate) fn people(s: &Session, gc: &GroupCallCtl, now: u64) -> Vec<Person> {
    let name_of = |key: &String| super::auth::member_username(&s.history, &gc.group_id, key);
    let here: HashSet<String> = gc.connected.lock().unwrap().values().cloned().collect();
    // Members heard in this call before. One of them not heard now either left, or is being
    // brought back — as the page was told it, so its two sources never disagree: a member
    // given up on is not shown as coming back, though the pair is still pursued. (One who left
    // and has said since that they are coming back is on their way in like anybody.)
    let heard: HashSet<String> = gc.takeover.heard.keys().filter_map(name_of).collect();
    let back: HashSet<String> = gc.stage.reconnecting().into_iter().collect();
    // Members on their way in: their offer for this call is in, or we sit in a room for
    // them. A way back in sits in one for every member of the group, in the call or not: of
    // those, only the ones believed in it when we came.
    let believed = |key: &&String| match &gc.rejoin {
        None => true,
        Some(rejoin) => [&rejoin.latest, &rejoin.was]
            .into_iter()
            .flatten()
            .any(|seen| seen.present.contains_key(*key)),
    };
    let coming: HashSet<String> = gc
        .legs_added
        .iter()
        .chain(gc.recovering.keys())
        .filter(believed)
        .chain(gc.caps_seen.keys())
        .filter_map(name_of)
        .collect();
    // Whose answer we named a winner for, as the ring's coordinator.
    let answered = |member: &client_core::GroupMember| {
        gc.answer_arbiters
            .get(&member.identity_key)
            .is_some_and(|arbiter| arbiter.winner().is_some())
    };
    // Nobody is rung for a call we came back to; a ring lasts as long as its deadline.
    let ringing = gc.rejoin.is_none() && now <= gc.deadline.ring_expires_at;
    let refused = |name: &str| s.group_seen.refused(&gc.call_instance, name);
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let members = s
        .history
        .group(&gc.group_id)
        .map(|g| g.members.clone())
        .unwrap_or_default();
    let standing = |member: &client_core::GroupMember| {
        let name = &member.username;
        if here.contains(name) {
            Some(Standing::In)
        } else if gc.departed.contains(name) {
            None
        } else if heard.contains(name) && !gc.returning.contains(name) {
            back.contains(name).then_some(Standing::Reconnecting)
        } else if coming.contains(name) || answered(member) {
            Some(Standing::Connecting)
        } else if ringing && gc.my_tickets.contains_key(name) && !refused(name) {
            Some(Standing::Ringing)
        } else {
            None
        }
    };
    let is_me = |member: &client_core::GroupMember| {
        let me = me.as_deref();
        me.is_some_and(|me| s.history.is_me(member, me))
    };
    let mut people: Vec<Person> = members
        .iter()
        .filter(|member| !is_me(member))
        .filter_map(|member| Some(person(s, gc, &member.username, standing(member)?)))
        .collect();
    // Heard, though the group's list here does not name them: they were just added, and the list
    // is on its way. (Somebody taken out is let go of: `outcall`.)
    for name in &here {
        if !people.iter().any(|p| p.username == *name) {
            people.push(person(s, gc, name, Standing::In));
        }
    }
    people.sort_by(|a, b| a.username.cmp(&b.username));
    people
}

/// The same for a ring this device answered and is on its way into: whose offer it holds is
/// in the call, the rest are being rung as it was.
pub(crate) fn people_joining(s: &Session, offer: &PendingGroupOffer, now: u64) -> Vec<Person> {
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let name_of = |key| super::auth::member_username(&s.history, &offer.group_id, key);
    let there: HashSet<String> = offer.offers.keys().filter_map(|key| name_of(key)).collect();
    let mut people: Vec<Person> = s
        .history
        .group(&offer.group_id)
        .map(|g| g.members.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|member| {
            let me = me.as_deref();
            !me.is_some_and(|me| s.history.is_me(member, me))
        })
        .map(|member| member.username.as_str())
        .filter_map(|name| {
            let state = if there.contains(name) {
                Standing::Connecting
            } else if now <= offer.deadline.ring_expires_at
                && !s.group_seen.refused(&offer.call_instance, name)
            {
                Standing::Ringing
            } else {
                return None;
            };
            Some(person_at(s, name, state, false))
        })
        .collect();
    people.sort_by(|a, b| a.username.cmp(&b.username));
    people
}

fn person(s: &Session, gc: &GroupCallCtl, username: &str, state: Standing) -> Person {
    person_at(s, username, state, gc.stage.speaks(username))
}

fn person_at(s: &Session, username: &str, state: Standing, speaking: bool) -> Person {
    Person {
        username: username.to_string(),
        state,
        gain: super::volume::level(&s.history, username),
        silenced: super::volume::is_muted(username),
        speaking,
    }
}

/// What a tile is drawn from besides the name: the pictures, asked for once per call (they
/// are far too big to come with every status).
#[derive(Serialize)]
pub struct Face {
    username: String,
    avatar: Option<String>,
}

#[derive(Serialize)]
pub struct Faces {
    me: Face,
    /// The group's other members, whether or not they are in the call.
    members: Vec<Face>,
}

/// Everybody a call of this group can show, with their pictures.
#[tauri::command]
pub async fn group_call_faces(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<Faces, String> {
    let s = state.inner.lock().await;
    faces(&s, &group_id)
}

fn faces(s: &Session, group_id: &str) -> Result<Faces, String> {
    let me = s.account.as_ref().ok_or("locked")?.account_id().to_string();
    let group = s.history.group(group_id).ok_or("no such group")?;
    Ok(Faces {
        members: group
            .members
            .iter()
            .filter(|member| !s.history.is_me(member, &me))
            .map(|member| Face {
                username: member.username.clone(),
                avatar: s.history.avatar_for_peer(&member.identity_key),
            })
            .collect(),
        me: Face {
            username: me,
            avatar: s.history.my_avatar().map(str::to_string),
        },
    })
}

#[cfg(test)]
#[path = "group_people_tests.rs"]
mod tests;
