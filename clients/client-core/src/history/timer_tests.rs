//! How long messages stay in a conversation: the contact and all of our devices may set it, and what
//! was set last stands, in whatever order it is heard.

use super::changes_tests::*;
use super::*;

const OWN_LAPTOP: &str = "me";
const MINUTE: Option<u64> = Some(60);
const HOUR: Option<u64> = Some(3_600);

/// As the contact's device tells it.
fn from_bob(secs: Option<u64>, at: Option<u64>) -> InboundEvent {
    InboundEvent::TimerUpdate {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        disappearing_secs: secs,
        at,
    }
}

/// As it goes to our other devices from the one that is `h`, whose key is `from`.
fn to_ours(h: &History, from: &str) -> InboundEvent {
    InboundEvent::SelfTimerUpdate {
        sender_identity_key: from.into(),
        peer_key: BOB.into(),
        disappearing_secs: h.timer(BOB),
        set: h.timer_set(BOB),
    }
}

fn set_at(h: &History) -> u64 {
    h.timer_set(BOB).expect("it was set").0
}

#[test]
fn of_two_that_cross_the_later_one_stands_on_both_sides() {
    let mut h = mine();
    h.set_timer_here(BOB, HOUR);
    let at = set_at(&h);
    h.apply(&from_bob(MINUTE, Some(at - 5_000)));
    assert_eq!(h.timer(BOB), HOUR, "theirs was before ours");
    h.apply(&from_bob(None, Some(at + 5_000)));
    assert_eq!(h.timer(BOB), None);
    // Our clock is behind theirs: what is set after theirs is later all the same.
    h.set_timer_here(BOB, MINUTE);
    assert!(set_at(&h) > at + 5_000);
    // A time that no clock shows is not taken for one, and stands in nobody's way.
    h.apply(&from_bob(HOUR, Some(u64::MAX)));
    assert_eq!(h.timer(BOB), HOUR);
    h.set_timer_here(BOB, None);
    assert!(h.timer(BOB).is_none() && set_at(&h) < u64::MAX / 2);
}

/// A version that does not say when means now.
#[test]
fn without_a_time_it_stands_after_what_was_there() {
    let mut h = mine();
    h.set_timer_here(BOB, HOUR);
    h.apply(&from_bob(MINUTE, None));
    assert_eq!(h.timer(BOB), MINUTE);
    h.apply(&InboundEvent::SelfTimerUpdate {
        sender_identity_key: PHONE.into(),
        peer_key: BOB.into(),
        disappearing_secs: None,
        set: None,
    });
    assert_eq!(h.timer(BOB), None);
}

/// This device was away for so long that nothing of it was kept for it: it asks, and hears how the
/// timer stands, whoever set it.
#[test]
fn a_device_that_was_away_hears_of_it_when_it_asks() {
    for by_bob in [false, true] {
        let (mut laptop, mut phone) = (mine(), mine());
        phone.set_self_device("ee", false);
        laptop.set_timer_here(BOB, HOUR);
        phone.apply(&to_ours(&laptop, OWN_LAPTOP));
        assert_eq!(phone.timer(BOB), HOUR);
        match by_bob {
            true => phone.apply(&from_bob(MINUTE, Some(set_at(&phone) + 9))),
            false => drop(phone.set_timer_here(BOB, MINUTE)),
        }
        let said = |from: &str, h: &History| InboundEvent::SelfNews {
            sender_identity_key: from.into(),
            news: OwnNews {
                set: (h.settings_to_tell().iter())
                    .filter_map(|slot| h.setting(slot).cloned())
                    .collect(),
                ..Default::default()
            },
        };
        // What it had itself changes nothing there.
        let old = said(OWN_LAPTOP, &laptop);
        phone.apply(&old);
        assert_eq!(phone.timer(BOB), MINUTE);
        laptop.apply(&said(PHONE, &phone));
        assert_eq!(
            (laptop.timer(BOB), set_at(&laptop)),
            (MINUTE, set_at(&phone))
        );
        // One of ours that was on its way all along comes too late.
        laptop.apply(&InboundEvent::SelfTimerUpdate {
            sender_identity_key: PHONE.into(),
            peer_key: BOB.into(),
            disappearing_secs: HOUR,
            set: Some((5, "ee".into())),
        });
        assert_eq!(laptop.timer(BOB), MINUTE);
    }
}

#[test]
fn a_timer_nobody_could_be_told_of_is_as_it_was() {
    let mut h = mine();
    h.set_timer_here(BOB, HOUR);
    let set = h.timer_set(BOB);
    let before = h.set_timer_here(BOB, None);
    h.timer_back(before);
    assert_eq!((h.timer(BOB), h.timer_set(BOB)), (HOUR, set));
}

/// Another device's chats are taken in, and the timer was still on there: it stays off.
#[test]
fn a_timer_that_was_turned_off_does_not_come_back_with_the_chats_of_another_device() {
    let mut there = mine();
    there.set_timer_here(BOB, HOUR);
    let mut here = mine();
    here.apply(&to_ours(&there, OWN_LAPTOP));
    here.set_timer_here(BOB, None);
    here.merge_from(&there);
    assert_eq!(here.timer(BOB), None);
    // Nor by the setting alone, whatever the chat says.
    here.set_timer(BOB, HOUR);
    here.merge_own_settings(&there);
    assert_eq!(here.timer(BOB), None);
    // The notes' neither, which has a setting of its own.
    let notes = crate::NOTE_TO_SELF_PEER;
    here.record(notes, Direction::Outgoing, "n", "n", 1);
    here.tell_of_note_timer(None);
    let mut old = mine();
    old.record(notes, Direction::Outgoing, "n", "n", 1);
    old.set_timer(notes, HOUR);
    here.merge_from(&old);
    assert_eq!(here.timer(notes), None);
    // A device that never knew the chat takes its timer over.
    let mut new = mine();
    new.merge_from(&there);
    assert_eq!(new.timer(BOB), HOUR);
    // One from before it was written down does not go back to the primary.
    let mut old = mine();
    old.set_timer(BOB, HOUR);
    let mut primary = mine();
    primary.set_self_device("0", true);
    primary.record(BOB, Direction::Incoming, "m", "m", 1);
    primary.merge_from(&old);
    assert_eq!(primary.timer(BOB), None);
}
