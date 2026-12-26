//! What is put down for a group: whom it is for, what the next change of the same thing does to it,
//! and what an older history and an older build make of it.

use super::*;
use crate::ChatPayload;

const G: &str = "g";

fn member(name: &str) -> GroupMember {
    GroupMember {
        username: name.into(),
        identity_key: format!("{name}-key"),
    }
}

/// Alice's history with a group of `members`.
fn with(members: &[&str]) -> History {
    let mut h = History::new();
    h.set_self_primary_key("alice-key");
    let g = h.groups.entry(G.into()).or_default();
    g.name = "walks".into();
    g.members = members.iter().map(|name| member(name)).collect();
    h
}

fn kinds(h: &History) -> Vec<&'static str> {
    let its = h.group_changes_in(G);
    its.iter()
        .map(|c| match c.payload().unwrap() {
            ChatPayload::GroupEdit { .. } => "edit",
            ChatPayload::GroupDeleteMsg { .. } => "delete",
            ChatPayload::GroupReaction { add: true, .. } => "react",
            ChatPayload::GroupReaction { .. } => "unreact",
            ChatPayload::GroupPinMsg { .. } => "pin",
            ChatPayload::GroupRename { .. } => "rename",
            ChatPayload::GroupTimer { .. } => "timer",
            ChatPayload::GroupLeave { .. } => "leave",
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn only_the_last_word_on_the_same_thing_is_told_and_nothing_of_a_deleted_message() {
    let mut h = with(&["alice", "bob"]);
    let [one, two] = [("one", 1), ("two", 2)].map(|(body, at)| Change {
        at: Some(at),
        ..Change::edit("m", body)
    });
    let react = |emoji, add| GroupNews::Reaction {
        msg_id: "m",
        emoji,
        add,
    };
    for news in [
        GroupNews::Edited(&one),
        GroupNews::Renamed { name: "one" },
        react("👍", true),
        GroupNews::Timer { secs: Some(60) },
        react("🎉", true),
        GroupNews::Edited(&two),
        react("👍", false),
        GroupNews::Renamed { name: "two" },
    ] {
        assert!(h.tell_group(G, news, 1));
    }
    assert_eq!(kinds(&h), ["timer", "react", "edit", "unreact", "rename"]);
    // With when it was made: another device may have edited it too.
    match h.group_changes_in(G)[2].payload() {
        Some(ChatPayload::GroupEdit { body, at, .. }) => {
            assert_eq!((body.as_str(), at), ("two", Some(2)));
        }
        other => panic!("{other:?}"),
    }
    h.tell_group(
        G,
        GroupNews::Pinned {
            msg_id: "other",
            pin: true,
        },
        1,
    );
    h.tell_group(G, GroupNews::Deleted { msg_id: "m" }, 1);
    assert_eq!(kinds(&h), ["timer", "rename", "pin", "delete"]);
    // The message went back to being typed: nobody has it.
    h.withdraw_group_changes_of("other");
    assert_eq!(kinds(&h), ["timer", "rename", "delete"]);
    assert!(!h.tell_group("another", GroupNews::Left, 1));
}

#[test]
fn it_is_for_the_others_and_stays_when_the_group_goes() {
    let mut h = with(&["alice", "bob", "carol"]);
    h.tell_group(G, GroupNews::Left, 1);
    h.delete_group(G);
    assert!(h.group(G).is_none() && h.leaves(G));
    let to = h.group_changes_for(G, false).unwrap();
    let to: Vec<&str> = to.iter().map(|l| l.member.username.as_str()).collect();
    assert_eq!(to, ["bob", "carol"]);
    // Told to everybody who has keys: that is all there is to do for now.
    let id = h.group_changes_in(G)[0].id.clone();
    let carols = ("mailbox".to_string(), "carol-key".to_string());
    let whose = vec![member("carol")];
    h.group_change_told(&id, Vec::new(), vec![carols], true, whose);
    assert!(h.groups_to_tell().is_empty() && !h.leaves(G));
    assert_eq!(h.group_changes_for(G, false), None);
    assert_eq!(h.group_changes_for(G, true).unwrap().len(), 1);
    assert_eq!(h.group_changes_wait_at("carol-key"), [G]);
    assert_eq!(h.group_changes_wait_at("mailbox"), [G]);
    // A round that was not about her, or did not get as far, leaves that as it is.
    h.group_change_told(&id, Vec::new(), Vec::new(), false, Vec::new());
    assert_eq!(h.group_changes_wait_at("carol-key"), [G]);
    assert_eq!(h.group_waits_until(100, 240), Some(241));
    assert_eq!(h.group_waits_until(241, 240), None);
    let month = 31 * 24 * 3600;
    assert_eq!(h.group_changes_wait_for(month).len(), 0);
}

/// Of what waits for devices without keys the oldest is forgotten, who is in the group last.
#[test]
fn what_waits_for_keys_has_a_bound() {
    let mut h = with(&["alice", "bob"]);
    let waits = || vec![("mailbox".to_string(), "bob-key".to_string())];
    let epoch = r#"{"t":"group_roster","epoch":{"group_id":"g","seq":1,"members":[],"admin_key":"",
        "admin_identity_key":"","prev_admin_key":null,"timestamp":0,"signature":""},"name":"g"}"#;
    let parsed: Option<ChatPayload> = serde_json::from_str(epoch).ok();
    let roster = parsed.expect("an epoch as it is on the wire");
    h.put_down(G, "epoch".into(), &roster, None, None, Vec::new(), 1);
    h.group_change_told("epoch", Vec::new(), waits(), true, Vec::new());
    for i in 0..WAITING_KEPT + 20 {
        let id = i.to_string();
        let news = GroupNews::Pinned {
            msg_id: &id,
            pin: true,
        };
        h.tell_group(G, news, 1);
        let id = h.group_changes.last().unwrap().id.clone();
        h.group_change_told(&id, Vec::new(), waits(), true, Vec::new());
    }
    assert_eq!(h.group_changes.len(), WAITING_KEPT);
    assert_eq!(h.group_changes[0].id, "epoch");
    assert_eq!(h.group_changes[1].about.as_deref(), Some("21"));
}

/// Nothing is written while there is nothing to tell; a kind this build does not know is no
/// reason for the history not to open.
#[test]
fn a_history_without_it_or_with_more_than_we_know_opens() {
    let mut h = with(&["alice", "bob"]);
    let plain = serde_json::to_value(&h).unwrap();
    assert!(plain.get("group_changes").is_none());
    h.tell_group(G, GroupNews::Renamed { name: "runs" }, 1);
    let mut later = serde_json::to_value(&h).unwrap();
    later["group_changes"][0]["payload"] = r#"{"t":"group_something_new","x":1}"#.into();
    later["group_changes"][0]["more"] = 1.into();
    let h: History = serde_json::from_value(later).unwrap();
    assert_eq!(h.groups_to_tell(), [G]);
    assert!(h.group_changes_in(G)[0].payload().is_none());
}

/// A picture too large to go with the list of who is in the group goes after it.
#[test]
fn a_large_picture_goes_after_the_list_and_not_with_it() {
    for (size, apart) in [(1_000, false), (33_000, true)] {
        let (admin, _) =
            crypto_core::create_account_with_username("alice", "Alice-Password-1!").unwrap();
        let ratchet = admin.ratchet_ref();
        let me = kt_log::GroupMemberEntry {
            username: "alice".into(),
            identity_key: ratchet.identity_key(),
        };
        let signing = ratchet.signing_key();
        let sign = |p: &[u8]| ratchet.sign(p);
        let first = kt_log::GroupEpoch::genesis(
            G.into(),
            vec![me.clone()],
            signing.clone(),
            me.identity_key.clone(),
            1,
            sign,
        );
        let mut h = History::new();
        h.start_group(&first, "walks", 1).unwrap();
        let picture = format!(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
            "A".repeat(size)
        );
        assert!(h.set_group_avatar(G, Some(picture.clone())));
        let bob = kt_log::GroupMemberEntry {
            username: "bob".into(),
            identity_key: "bob-key".into(),
        };
        let both = vec![me.clone(), bob];
        let key = me.identity_key.clone();
        let next =
            kt_log::GroupEpoch::next(1, G.into(), both, signing.clone(), key, signing, 2, sign);
        h.hand_on_epoch(&next, 2).unwrap();
        h.lists_as_of_now(G, 2);
        let its = h.group_changes_in(G);
        let with = |c: &PendingGroupChange| match c.payload().unwrap() {
            ChatPayload::GroupRoster { avatar, .. } => (true, avatar),
            ChatPayload::GroupAvatar { avatar, .. } => (false, avatar),
            other => panic!("{other:?}"),
        };
        let its: Vec<_> = its[1..].iter().map(with).collect();
        match apart {
            false => assert_eq!(its, [(true, Some(picture))]),
            true => assert_eq!(its, [(true, None), (false, Some(picture))]),
        }
        // Signed before: refused, and nothing more is put down.
        let put_down = h.group_changes.len();
        assert!(h.hand_on_epoch(&next, 3).is_err());
        assert_eq!(h.group_changes.len(), put_down);
    }
}

/// A member who has no keys is noted once, whatever else is sent meanwhile, until there are some.
#[test]
fn a_member_without_keys_is_noted_once_and_until_there_are_some() {
    let mut h = with(&["alice", "bob", "carol"]);
    let (bob, carol) = (member("bob"), member("carol"));
    let both = [bob.clone(), carol.clone()];
    let without = std::slice::from_ref(&carol);
    assert!(h.note_without_keys(G, without, std::slice::from_ref(&bob), 1));
    // The relay lists devices for her: reached, as far as that goes.
    assert!(!h.note_left_out(G, &[], &both, 2));
    assert!(!h.note_without_keys(G, without, std::slice::from_ref(&bob), 3));
    let g = h.group(G).unwrap();
    assert_eq!((g.left_out.len(), g.messages.len()), (1, 1));
    assert!(!h.name_taken(G, "carol"), "her calls are not kept from her");
    assert!(!h.note_without_keys(G, &[], &both, 4));
    assert!(h.group(G).unwrap().left_out.is_empty());
}

/// For a look at it with an older build: written where $LATER says.
#[test]
fn a_history_with_all_of_it_is_written_and_read_back() {
    let mut h = with(&["alice", "bob", "carol"]);
    h.record("bob", Direction::Outgoing, "m", "hi", 1);
    h.tell_group(G, GroupNews::Renamed { name: "walks" }, 1);
    let carol = member("carol");
    h.note_without_keys(G, std::slice::from_ref(&carol), &[], 1);
    let json = serde_json::to_string(&h).unwrap();
    if let Ok(file) = std::env::var("LATER") {
        std::fs::write(file, &json).unwrap();
    }
    let again: History = serde_json::from_str(&json).unwrap();
    assert_eq!(again.groups_to_tell(), [G]);
    assert_eq!(
        again.group(G).unwrap().left_out,
        h.group(G).unwrap().left_out
    );
}
