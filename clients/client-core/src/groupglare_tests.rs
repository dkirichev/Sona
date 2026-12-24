use super::*;

fn rank(keeps_rule: bool, account: &str) -> Rank {
    Rank {
        keeps_rule,
        account: account.into(),
        device: format!("{account}-device"),
        call_instance: format!("call-of-{account}"),
    }
}

#[test]
fn offers_say_that_the_rule_is_kept() {
    assert!(keeps_the_rule(&offer_caps()));
    assert!(!keeps_the_rule(&crate::groupshare::caps_for(true)));
    assert!(!keeps_the_rule(&[]));
}

/// However many calls ring, and whichever of their starters know the rule: every starter
/// compares its own with each of the others, and all but one of those who know the rule give
/// theirs up — all of them if there is one who does not.
#[test]
fn every_starter_comes_to_the_same_answer() {
    let names = ["b", "a", "d", "c"];
    for n in 1..=names.len() {
        for known in 0..(1u32 << n) {
            let calls: Vec<Rank> = (0..n)
                .map(|i| rank(known & (1 << i) != 0, names[i]))
                .collect();
            let stays = |call: &&Rank| {
                !call.keeps_rule // rings on whatever happens
                    || calls.iter().filter(|c| c != call).all(|theirs| {
                        decide(OwnCall::Alone, call, Some(theirs), false) == Glare::Wait
                    })
            };
            let left: Vec<&Rank> = calls.iter().filter(stays).collect();
            let old = calls.iter().filter(|c| !c.keeps_rule).count();
            assert_eq!(left.len(), old.max(1), "{calls:?}");
            // And it is the one every bystander prefers.
            if old <= 1 {
                assert!(calls.iter().all(|c| c == left[0] || left[0].before(c)));
            }
        }
    }
}

#[test]
fn nothing_is_decided_between_two_that_do_not_know_the_rule() {
    let (a, b) = (rank(false, "a"), rank(false, "b"));
    assert!(!a.before(&b) && !b.before(&a) && !a.decides(&b));
}

/// Two devices of one account that both started: one order for everybody all the same.
#[test]
fn two_devices_of_one_account_are_told_apart() {
    let (mut a, mut b) = (rank(true, "a"), rank(true, "a"));
    a.device = "1".into();
    b.device = "2".into();
    assert!(a.before(&b) && !b.before(&a));
}

#[test]
fn a_call_somebody_is_in_is_not_given_up() {
    let (ours, theirs) = (rank(true, "b"), rank(true, "a"));
    let of = |own| decide(own, &ours, Some(&theirs), false);
    assert_eq!(of(OwnCall::Alone), Glare::Join);
    assert_eq!(of(OwnCall::Joined { heard: false }), Glare::Wait);
    assert_eq!(of(OwnCall::Joined { heard: true }), Glare::ShowIn);
    // Nor is theirs, whatever the order says: its starter stays where somebody is.
    let ours = rank(true, "0");
    assert_eq!(
        decide(OwnCall::Alone, &ours, Some(&theirs), true),
        Glare::Join
    );
    assert_eq!(decide(OwnCall::Alone, &ours, None, true), Glare::Join);
}

#[test]
fn a_call_nobody_was_offered_goes_first_and_one_being_set_up_waits() {
    for theirs in [Some(rank(true, "z")), Some(rank(false, "z")), None] {
        let ours = rank(true, "a");
        let theirs = theirs.as_ref();
        assert_eq!(
            decide(OwnCall::Preparing, &ours, theirs, false),
            Glare::Join
        );
        assert_eq!(decide(OwnCall::Starting, &ours, theirs, true), Glare::Wait);
        // Not a word from their starter yet: nothing is given up on a guess.
        assert_eq!(decide(OwnCall::Alone, &ours, None, false), Glare::Wait);
    }
}
