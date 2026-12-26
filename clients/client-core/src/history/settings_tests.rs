//! Two people change one setting of a group, and it ends the same everywhere: whoever told first,
//! in whatever order it arrives (`history::settings`).

use super::super::circle_tests::{Circle, G};
use super::*;

const PICTURES: [&str; 3] = [
    "data:image/png;base64,iVBORw0KGgo=",
    "data:image/png;base64,iVBORw0KGgoAAAA=",
    "data:image/png;base64,iVBORw0KGgoBBBB=",
];
const ALL: [&str; 4] = ["name", "timer", "picture", "pin"];

/// `device` sets `which` to the `n`th value, and puts that down for the others.
fn set(c: &mut Circle, device: &str, which: &str, n: usize) {
    let h = c.at(device);
    let (name, pin) = (format!("name {n}"), n % 2 == 1);
    let news = match which {
        "name" => {
            assert!(h.rename_group(G, &name));
            GroupNews::Renamed { name: &name }
        }
        "timer" => {
            h.set_group_timer(G, Some(60 + n as u64));
            GroupNews::Timer {
                secs: Some(60 + n as u64),
            }
        }
        "picture" => {
            h.set_group_avatar(G, Some(PICTURES[n % 3].into()));
            GroupNews::Picture
        }
        _ => {
            h.set_group_msg_pinned(G, "m", pin);
            GroupNews::Pinned { msg_id: "m", pin }
        }
    };
    assert!(h.tell_group(G, news, 1));
}

/// Name, timer, picture, and whether the message `m` is pinned (`None`: it is not here).
type Settings = (String, Option<u64>, Option<String>, Option<bool>);

fn settings(c: &Circle, device: &str) -> Settings {
    let g = c.devices[device].group(G).expect("the group");
    let m = g.messages.iter().find(|m| m.msg_id == "m");
    (
        g.name.clone(),
        g.disappearing_secs,
        g.avatar.clone(),
        m.map(|m| m.pinned),
    )
}

fn all_alike(c: &Circle, devices: &[&str], what: &str) -> Settings {
    let first = settings(c, devices[0]);
    for device in devices {
        assert_eq!(settings(c, device), first, "{device}: {what}");
    }
    first
}

/// The clock of `device` said `at` as it set `which` last.
fn set_at(c: &mut Circle, device: &str, which: &str, at: u64) {
    let h = c.at(device);
    let g = h.groups.get_mut(G).unwrap();
    let set = match which {
        "name" => g.set.name.as_mut(),
        "timer" => g.set.timer.as_mut(),
        "picture" => g.set.picture.as_mut(),
        _ => g.set.pins.get_mut("m").map(|p| &mut p.set),
    };
    set.unwrap().at = at;
    for change in &mut h.group_changes {
        let text = change.payload_for_tests();
        let mut payload: serde_json::Value = serde_json::from_str(text).unwrap();
        let kind = payload["t"].as_str().unwrap();
        let its = match which {
            "name" => kind == "group_rename",
            "timer" => kind == "group_timer",
            "picture" => kind == "group_avatar",
            _ => kind == "group_pin_msg",
        };
        if its {
            payload["at"] = at.into();
            *text = payload.to_string();
        }
    }
}

const IN_IT: [&str; 5] = ["ann", "ann-tablet", "bob", "bob-tablet", "dana"];

/// Ann and Bob change the same in the same moment, both online. Every device has the later one,
/// theirs too, whoever told first and whichever arrives first.
#[test]
fn of_two_changes_at_once_the_later_one_stands_on_every_device() {
    for which in ALL {
        // (At the same moment the greater key decides.)
        for (anns, bobs, stands) in [(10, 20, "bob"), (20, 10, "ann"), (15, 15, "bob")] {
            for order in 0..4 {
                let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
                set(&mut c, "ann", which, 1);
                set(&mut c, "bob", which, 2);
                set_at(&mut c, "ann", which, anns);
                set_at(&mut c, "bob", which, bobs);
                let wanted = settings(&c, stands);
                c.tell("ann");
                c.tell("bob");
                for (n, to) in IN_IT.iter().enumerate() {
                    let ann_first = (order + n) % 2 == 0;
                    let (one, other) = if ann_first {
                        ("ann", "bob")
                    } else {
                        ("bob", "ann")
                    };
                    c.all_from(to, one);
                    if order > 1 {
                        c.reopen(to);
                    }
                    c.all_from(to, other);
                }
                c.settle();
                let what = format!("{which}, {stands}'s, {order}");
                assert_eq!(all_alike(&c, &IN_IT, &what), wanted, "{what}");
            }
        }
    }
}

/// Bob's tablet has no network for a while. Whatever it set is told later, and stands only if it
/// was the later one; and what was set on Bob's own phone meanwhile counts as anybody's.
#[test]
fn a_change_told_hours_later_does_not_replace_a_later_one() {
    for which in ALL {
        for other in ["dana", "bob"] {
            let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
            set(&mut c, "bob-tablet", which, 1);
            set_at(&mut c, "bob-tablet", which, 1_000);
            set(&mut c, other, which, 2);
            let wanted = settings(&c, other);
            c.tell(other);
            for to in IN_IT.iter().filter(|to| **to != "bob-tablet") {
                c.all_from(to, other);
            }
            // It tells without having read anything.
            c.tell("bob-tablet");
            c.settle();
            assert_eq!(all_alike(&c, &IN_IT, which), wanted, "{which}, {other}");
        }
    }
}

/// A change made with another in view is the later one, though the clock it is made by is behind; and
/// no clock is so far ahead that nobody can change anything after it.
#[test]
fn a_clock_that_runs_ahead_does_not_have_the_last_word() {
    let year = 365 * 24 * 3600 * 1000;
    for ahead in [edits::unix_now_ms() + 3 * year, LATEST - 1, LATEST] {
        for which in ALL {
            let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
            set(&mut c, "bob", which, 1);
            set_at(&mut c, "bob", which, ahead);
            c.settle();
            for n in 2..6 {
                let device = ["dana", "ann", "bob-tablet", "ann-tablet"][n - 2];
                set(&mut c, device, which, n);
                let wanted = settings(&c, device);
                c.settle();
                let what = format!("{which} {n} after {ahead}");
                assert_eq!(all_alike(&c, &IN_IT, &what), wanted, "{what}");
            }
        }
    }
    // Later than that is as if it did not say.
    assert!(EditedAt::set(Some(LATEST + 1), "bob").is_none());
    assert!(EditedAt::set(Some(LATEST), "bob").is_some());
}

/// Dana was taken off the group and is let in again. Bob had the new list first and set something
/// at once: his word reaches her before the list does, which was made before that.
#[test]
fn a_list_does_not_put_back_what_was_set_after_it() {
    for which in ["name", "timer", "picture"] {
        for again in [true, false] {
            let who = if again { "dana" } else { "eli" };
            let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
            set(&mut c, "ann", which, 1);
            c.settle();
            if again {
                c.change_members(who, false);
                c.settle();
                set(&mut c, "ann", which, 2);
                c.settle();
            }
            c.change_members(who, true);
            c.tell("ann");
            c.all_from("bob", "ann");
            set(&mut c, "bob", which, 4);
            let wanted = settings(&c, "bob");
            c.tell("bob");
            c.all_from(who, "bob");
            c.reopen(who);
            c.all_from(who, "ann");
            c.settle();
            let has = settings(&c, who);
            assert_eq!(
                (has.0, has.1, has.2),
                (wanted.0, wanted.1, wanted.2),
                "{which}, {who}"
            );
        }
    }
}

/// Eli is let in while Bob, who has not heard of that, changes something. Ann's list has it as it
/// was, and Bob told those who were there: Eli hears it from Bob once he has the list. The same if
/// Bob had not told anybody yet, and if it was set on his tablet; and of an older admin's list.
#[test]
fn who_is_let_in_meanwhile_hears_of_it_from_who_changed_it() {
    for which in ["name", "timer", "picture"] {
        for told in [true, false] {
            for device in ["bob", "bob-tablet"] {
                for older in [&[][..], &["ann"][..]] {
                    let mut c = Circle::of(&["ann", "bob", "dana"], older);
                    c.change_members("eli", true);
                    c.tell("ann");
                    set(&mut c, device, which, 5);
                    if told {
                        c.tell(device);
                    }
                    c.settle();
                    let wanted = settings(&c, device);
                    let what = format!("{which} by {device}, told {told}, {older:?}");
                    all_alike(&c, &IN_IT, &what);
                    let has = settings(&c, "eli");
                    assert_eq!(
                        (has.0, has.1, has.2),
                        (wanted.0, wanted.1, wanted.2),
                        "{what}"
                    );
                    // Once.
                    assert!(c.devices[device].group_changes_in(G).is_empty());
                }
            }
        }
    }
}

/// Somebody who is in the group and gets a list with settings set before what they have keeps
/// theirs; with later ones, takes them over. From somebody else than the admin's device what goes
/// beside a list says nothing.
#[test]
fn a_list_tells_a_member_only_what_is_newer() {
    let beside = |at| {
        let set = EditedAt {
            at,
            by: "bob".into(),
        };
        Beside {
            since: vec![0; 3],
            set: SetTimes {
                name: Some(set),
                ..Default::default()
            },
        }
    };
    let told = |at, from: &str| {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        set(&mut c, "dana", "name", 7);
        set_at(&mut c, "dana", "name", 100);
        let people = [("ann", "ann"), ("bob", "bob"), ("dana", "dana")];
        c.at("dana").apply(&InboundEvent::GroupRosterUpdate {
            sender_identity_key: from.into(),
            epoch: super::super::known_names_tests::list(1, &people),
            name: "theirs".into(),
            disappearing_secs: Some(0),
            avatar: None,
            beside: Some(beside(at)),
        });
        settings(&c, "dana").0
    };
    assert_eq!(told(99, "ann"), "name 7");
    assert_eq!(told(101, "ann"), "theirs");
    assert_eq!(told(LATEST, "ann"), "theirs");
    assert_eq!(told(LATEST + 1, "ann"), "name 7", "as if it did not say");
    assert_eq!(told(101, "bob"), "name 7");
}

/// A pin reaches a device before the message it is of, from somebody else than who wrote that. It
/// waits, also over a restart; of two, the later one.
#[test]
fn a_pin_that_comes_before_its_message_waits_for_it() {
    for first in [true, false] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        c.at("dana").delete_group_message(G, "m");
        for (from, at, pin) in [("ann", 10, first), ("bob", 20, !first)] {
            c.at("dana").apply(&InboundEvent::GroupMessagePinned {
                sender_identity_key: from.into(),
                group_id: G.into(),
                msg_id: "m".into(),
                pin,
                at: Some(at),
            });
            c.reopen("dana");
        }
        c.at("dana").apply(&InboundEvent::GroupMessage {
            sender_identity_key: "bob".into(),
            group_id: G.into(),
            msg_id: "m".into(),
            body: "hi".into(),
            sent_at: 1,
            expire_secs: None,
            reply: None,
            forwarded: false,
            sticker: None,
            after: None,
            epoch: None,
        });
        assert_eq!(settings(&c, "dana").3, Some(!first));
    }
    // Those of messages that never come are not kept without end.
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    set(&mut c, "dana", "pin", 1);
    for n in 0..1_000 {
        c.at("dana").apply(&InboundEvent::GroupMessagePinned {
            sender_identity_key: "bob".into(),
            group_id: G.into(),
            msg_id: format!("never {n}"),
            pin: true,
            at: Some(n),
        });
    }
    let pins = &c.devices["dana"].group(G).unwrap().set.pins;
    assert!(pins.len() <= PINS_EARLY + 1 && pins.contains_key("m"));
    assert!(pins.contains_key("never 999"));
}

/// A device nobody has placed yet changes something; what is known of it by then is judged by the time
/// it says, not by when that was found out.
#[test]
fn a_change_that_waited_for_its_device_is_judged_by_its_time() {
    for (at, stands) in [(99, false), (101, true)] {
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        c.at("dana").apply(&InboundEvent::GroupRenamed {
            sender_identity_key: "bobs-new".into(),
            group_id: G.into(),
            name: "his".into(),
            at: Some(at),
        });
        set(&mut c, "ann", "name", 3);
        set_at(&mut c, "ann", "name", 100);
        c.settle();
        c.reopen("dana");
        let his = ["bob", "bob-tablet", "bobs-new"];
        let his = his
            .map(|key| super::super::claims_tests::own(if key == "bob" { "0" } else { key }, key));
        let found = super::super::claims_tests::roster(0, 1, &his);
        super::super::claims_tests::learn(c.at("dana"), "bob", &found);
        assert_eq!(c.at("dana").release_known(G, unix_now()).len(), 1);
        assert_eq!(settings(&c, "dana").0 == "his", stands, "{at}");
    }
}

/// Two such devices, and the one that made the earlier change is placed first: the other's goes on
/// waiting, and stands once it is known whose that is.
#[test]
fn a_later_change_goes_on_waiting_when_an_earlier_one_is_placed() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    for (device, name, at) in [("anns-new", "hers", 200), ("bobs-new", "his", 100)] {
        c.at("dana").apply(&InboundEvent::GroupRenamed {
            sender_identity_key: device.into(),
            group_id: G.into(),
            name: name.into(),
            at: Some(at),
        });
    }
    for (who, device, name) in [("bob", "bobs-new", "his"), ("ann", "anns-new", "hers")] {
        let its = [who.to_string(), format!("{who}-tablet"), device.to_string()];
        let its = its.map(|key| {
            let id = if key == who { "0" } else { key.as_str() };
            super::super::claims_tests::own(id, &key)
        });
        let found = super::super::claims_tests::roster(0, 1, &its);
        super::super::claims_tests::learn(c.at("dana"), who, &found);
        assert_eq!(c.at("dana").release_known(G, unix_now()).len(), 1, "{who}");
        assert_eq!(settings(&c, "dana").0, name);
    }
}

/// Bob's change still waits for Dana, whose v0.1.75 would take it as it comes. Ann's later one
/// reaches him first: then Dana is not told his any more, and keeps Ann's.
#[test]
fn what_a_later_change_replaced_is_not_told_any_more() {
    for which in ALL {
        let mut c = Circle::of(&["ann", "bob", "dana"], &["dana"]);
        set(&mut c, "bob", which, 1);
        set_at(&mut c, "bob", which, 100);
        set(&mut c, "ann", which, 2);
        let wanted = settings(&c, "ann");
        c.tell("ann");
        c.all_from("dana", "ann");
        c.all_from("bob", "ann");
        c.settle();
        assert_eq!(all_alike(&c, &IN_IT, which), wanted, "{which}");
    }
}

/// With members of v0.1.75 it is as it was: what they say replaces what is there, unless something
/// set here is still to be told; and what they are told they take as it comes.
#[test]
fn without_a_time_the_last_one_told_stands() {
    for which in ALL {
        let mut c = Circle::of(&["ann", "bob", "dana"], &["bob", "bob-tablet"]);
        set(&mut c, "ann", which, 1);
        c.settle();
        set(&mut c, "bob", which, 2);
        let bobs = settings(&c, "bob");
        c.settle();
        assert_eq!(all_alike(&c, &IN_IT, which), bobs, "{which}");
        // Ann's is still to be told: hers goes to all of them behind his.
        set(&mut c, "ann", which, 3);
        let anns = settings(&c, "ann");
        set(&mut c, "bob", which, 4);
        c.tell("bob");
        for to in IN_IT {
            c.all_from(to, "bob");
        }
        c.settle();
        assert_eq!(all_alike(&c, &IN_IT, which), anns, "{which}");
    }
}

/// A device of ours that is linked again takes over what was set later on the other.
#[test]
fn of_two_histories_the_later_settings_stand() {
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    for (n, which) in ALL.iter().enumerate() {
        set(&mut c, "bob", which, 1);
        set_at(&mut c, "bob", which, 100);
        set(&mut c, "bob-tablet", which, 2);
        set_at(&mut c, "bob-tablet", which, 99 + 2 * (n as u64 % 2));
    }
    let (phone, tablet) = (settings(&c, "bob"), settings(&c, "bob-tablet"));
    let other = c.devices["bob"].clone();
    c.at("bob-tablet").merge_from(&other);
    let now = settings(&c, "bob-tablet");
    assert_eq!(now, (phone.0, tablet.1, phone.2, tablet.3));
}

/// A history of v0.1.75 opens as it was, and one in which none of this was used is written without
/// a word of it: that version, which skips what it does not know, opens every one written here.
#[test]
fn a_v0_1_75_history_opens_and_goes_back() {
    const NEW: [&str; 3] = ["set", "let_in", "leaves"];
    let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
    let untouched = c.devices["dana"].export_plaintext();
    let value: serde_json::Value = serde_json::from_slice(&untouched).unwrap();
    let group = &value["groups"][G];
    assert!(group.is_object() && NEW.iter().all(|field| group.get(field).is_none()));
    assert!(value.get("left_groups").is_none());

    for which in ALL {
        set(&mut c, "dana", which, 1);
    }
    let here = settings(&c, "dana");
    let mut value: serde_json::Value =
        serde_json::from_slice(&c.devices["dana"].export_plaintext()).unwrap();
    assert!(value["groups"][G]["set"].is_object());
    // As v0.1.75 has it.
    for field in NEW {
        value["groups"][G].as_object_mut().unwrap().remove(field);
    }
    let old = History::import_plaintext(value.to_string().as_bytes()).expect("a v0.1.75 history");
    c.devices.insert("dana".into(), old);
    assert_eq!(settings(&c, "dana"), here);
    assert!(c.devices["dana"].group(G).unwrap().set.is_empty());
    // A change made now is the later one of the two, as nothing is said of the other.
    set(&mut c, "bob", "name", 2);
    c.settle();
    assert_eq!(settings(&c, "dana").0, "name 2");
}

/// Whatever is done, by whomever, told whenever, arriving in any order: when all of it has arrived the
/// group is the same on every device that is in it.
#[test]
fn whatever_the_order_all_end_alike() {
    // (SONA_SEEDS=400 for more of them.)
    let seeds = std::env::var("SONA_SEEDS").ok();
    let seeds = seeds.map_or(40, |n| n.parse().unwrap());
    for seed in 1..=seeds {
        let mut state = u64::wrapping_mul(seed, 0x9E37_79B9_7F4A_7C15) | 1;
        let mut dice = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        let mut c = Circle::of(&["ann", "bob", "dana"], &[]);
        let mut said = Vec::new();
        let mut was_out = vec!["eli"];
        for n in 0..60 {
            let mut inside: Vec<&str> = [&IN_IT[..], &["eli"]].concat();
            inside.retain(|device| c.is_in(device));
            let device = inside[dice(inside.len())];
            match dice(12) {
                0..=2 => {
                    let which = ALL[dice(4)];
                    if which != "pin" || !was_out.contains(&device) {
                        set(&mut c, device, which, n);
                        said.push(format!("{device} sets {which} {n}"));
                    }
                }
                3..=5 => {
                    c.tell(device);
                    said.push(format!("{device} tells"));
                }
                6 if !c.members("ann").contains(&"eli".to_string()) => {
                    c.change_members("eli", true);
                    said.push("eli is added".into());
                }
                7 if c.is_in("dana") && c.members("ann").contains(&"dana".to_string()) => {
                    // (What she says after she was taken off, and before she knows, is not told here.)
                    c.settle();
                    c.change_members("dana", false);
                    was_out.push("dana");
                    c.tell("ann");
                    c.all_from("dana", "ann");
                    said.push("dana is removed".into());
                }
                8 if !c.members("ann").contains(&"dana".to_string()) => {
                    c.change_members("dana", true);
                    said.push("dana is let in again".into());
                }
                _ => {
                    let mut ways: Vec<_> = c.under_way.iter().collect();
                    ways.retain(|(_, posts)| !posts.is_empty());
                    let mut ways: Vec<_> = ways.into_iter().map(|(way, _)| way.clone()).collect();
                    ways.sort();
                    if !ways.is_empty() {
                        let (to, from) = ways[dice(ways.len())].clone();
                        c.arrives(&to, &from);
                        said.push(format!("{to} hears from {from}"));
                    }
                }
            }
        }
        c.settle();
        let anns = settings(&c, "ann");
        let mut members = c.members("ann");
        members.sort();
        let all = [&IN_IT[..], &["eli"]].concat();
        for device in all.into_iter().filter(|device| c.is_in(device)) {
            let has = settings(&c, device);
            let what = || format!("seed {seed}, {device}: {said:#?}");
            assert_eq!(
                (&has.0, has.1, &has.2),
                (&anns.0, anns.1, &anns.2),
                "{}",
                what()
            );
            if !was_out.contains(&device) {
                assert_eq!(has.3, anns.3, "{}", what());
            }
            let mut its = c.members(device);
            its.sort();
            assert_eq!(its, members, "{}", what());
        }
    }
}
