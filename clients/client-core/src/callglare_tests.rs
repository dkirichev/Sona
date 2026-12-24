use super::*;
use crate::callstate::{CallRegistry, CallTerminalReason, OfferDecision};

fn new() -> Vec<String> {
    crate::media::local_caps()
}

/// What a version from before the rule advertises.
fn old() -> Vec<String> {
    vec!["media2".into(), "resume2".into()]
}

/// What 0.1.74 advertises: the rule, by the accounts' keys.
fn accounts() -> Vec<String> {
    vec!["media2".into(), "resume2".into(), "glare1".into()]
}

/// A side whose calling device is its account's primary.
fn one(key: &str) -> Side<'_> {
    Side {
        device: key,
        account: Some(key),
    }
}

#[test]
fn both_sides_keep_the_same_call() {
    assert!(peer_keeps_the_rule(&new()) && peer_compares_devices(&new()));
    assert!(peer_keeps_the_rule(&accounts()) && !peer_compares_devices(&accounts()));
    for caps in [new(), accounts()] {
        for (a, b) in [("aaaa", "bbbb"), ("Zz", "aa"), ("+/", "0A")] {
            assert_eq!(decide(OwnCall::Ringing, one(a), one(b), &caps), Glare::Hold);
            assert_eq!(
                decide(OwnCall::Ringing, one(b), one(a), &caps),
                Glare::Withdraw
            );
        }
    }
}

/// Somebody whose account has another key now than the other end goes by: whatever the two make
/// of the accounts, the devices are the same two for both.
#[test]
fn a_key_the_other_end_has_not_accepted_yet_changes_nothing() {
    let keys = ["a", "b", "c", "d"];
    for ours in keys {
        for theirs in keys.into_iter().filter(|k| *k != ours) {
            for known_as in keys {
                // Here they are still known by `known_as`; they themselves know better.
                let as_seen_here = Side {
                    device: theirs,
                    account: Some(known_as),
                };
                let here = decide(OwnCall::Ringing, one(ours), as_seen_here, &new());
                let there = decide(OwnCall::Ringing, one(theirs), one(ours), &new());
                assert!(
                    matches!(
                        (here, there),
                        (Glare::Hold, Glare::Withdraw) | (Glare::Withdraw, Glare::Hold)
                    ),
                    "{ours}, {theirs} known as {known_as}: {here:?}, {there:?}"
                );
            }
        }
    }
}

#[test]
fn a_peer_that_does_not_know_the_rule_keeps_its_call() {
    for (ours, theirs) in [("a", "b"), ("b", "a")] {
        assert_eq!(
            decide(OwnCall::Ringing, one(ours), one(theirs), &old()),
            Glare::Withdraw
        );
    }
}

#[test]
fn a_call_the_peer_was_never_offered_is_the_one_to_go() {
    let unknown = Side {
        device: "l",
        account: None,
    };
    for (ours, theirs) in [(one("a"), "b"), (one("b"), "a"), (unknown, "b")] {
        for caps in [new(), accounts(), old()] {
            assert_eq!(
                decide(OwnCall::Preparing, ours, one(theirs), &caps),
                Glare::Withdraw
            );
            assert_eq!(
                decide(OwnCall::Answered, ours, one(theirs), &caps),
                Glare::Busy
            );
        }
    }
    // A linked device that does not know its account's key: the devices' are enough.
    let ringing = |caps: Vec<String>| decide(OwnCall::Ringing, unknown, one("b"), &caps);
    assert_eq!(ringing(accounts()), Glare::Busy);
    assert_eq!(ringing(new()), Glare::Withdraw);
}

/// One of two devices calling each other, as far as the rule and the registry go. (The
/// shell's handlers are run over the same orders in `call::glare_tests`.)
#[derive(Clone)]
struct Device {
    key: &'static str,
    keeps_rule: bool,
    calls: CallRegistry,
    /// Its own call: placed, and still ringing out.
    own: bool,
    rings: bool,
    held: bool,
}

/// What travels between the two, each way in its own order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sent {
    Offer,
    Withdrawn,
    Busy,
}

const CALLS: [&str; 2] = [
    "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
    "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
];
const OFFER: &str = "0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c";

#[derive(Clone)]
struct World {
    sides: [Device; 2],
    /// On the way to side n.
    to: [Vec<Sent>; 2],
    pressed: [bool; 2],
}

impl World {
    fn press(&mut self, at: usize) {
        self.pressed[at] = true;
        if self.sides[at].rings {
            return; // the phone rings: its button is Accept now
        }
        self.sides[at].own = true;
        self.to[1 - at].push(Sent::Offer);
    }

    fn deliver(&mut self, at: usize, what: Sent) {
        let theirs = CALLS[1 - at];
        let (their_key, their_caps) = {
            let peer = &self.sides[1 - at];
            (peer.key, if peer.keeps_rule { new() } else { old() })
        };
        let side = &mut self.sides[at];
        match what {
            Sent::Offer => {
                if side.calls.terminal_reason(theirs).is_none() && side.own {
                    let glare = if side.keeps_rule {
                        decide(OwnCall::Ringing, one(side.key), one(their_key), &their_caps)
                    } else {
                        Glare::Busy
                    };
                    match glare {
                        Glare::Withdraw => {
                            side.own = false;
                            self.to[1 - at].push(Sent::Withdrawn);
                        }
                        Glare::Hold => {
                            side.held = true;
                            return;
                        }
                        Glare::Busy => {
                            self.to[1 - at].push(Sent::Busy);
                            return;
                        }
                    }
                }
                let side = &mut self.sides[at];
                let decision = side.calls.receive_offer(theirs, OFFER, 100, 145, 101, 0);
                side.rings = decision == OfferDecision::Ring;
            }
            Sent::Withdrawn => {
                side.calls
                    .record_terminal(theirs, OFFER, CallTerminalReason::Busy, 102, 0);
                side.rings = false;
                side.held = false;
            }
            Sent::Busy => side.own = false,
        }
    }

    /// Every order the presses and the deliveries can come in; within one direction things
    /// arrive as they were sent, or (`reorder`) in any order.
    fn every_order(&self, reorder: bool, ends: &mut Vec<World>) {
        let mut over = true;
        for at in 0..2 {
            if !self.pressed[at] {
                over = false;
                let mut next = self.clone();
                next.press(at);
                next.every_order(reorder, ends);
            }
            let waiting = self.to[at].len();
            for i in 0..if reorder { waiting } else { waiting.min(1) } {
                over = false;
                let mut next = self.clone();
                let what = next.to[at].remove(i);
                next.deliver(at, what);
                next.every_order(reorder, ends);
            }
        }
        if over {
            ends.push(self.clone());
        }
    }
}

fn ends(keeps: [bool; 2], keys: [&'static str; 2], reorder: bool) -> Vec<World> {
    let side = |at: usize| Device {
        key: keys[at],
        keeps_rule: keeps[at],
        calls: CallRegistry::default(),
        own: false,
        rings: false,
        held: false,
    };
    let world = World {
        sides: [side(0), side(1)],
        to: [Vec::new(), Vec::new()],
        pressed: [false; 2],
    };
    let mut ends = Vec::new();
    world.every_order(reorder, &mut ends);
    ends
}

/// Whoever presses first and whatever arrives in whatever order: one call is left, ringing
/// at the other side — with a peer from before the rule on either end as well.
#[test]
fn every_interleaving_leaves_exactly_one_call_and_it_rings() {
    for keys in [["a", "b"], ["b", "a"]] {
        for keeps in [[true, true], [true, false], [false, true]] {
            let ends = ends(keeps, keys, true);
            // Whoever presses first: rung before pressing, or both offers under way — then ours
            // read first, theirs first, or the withdrawal overtaking the offer.
            assert!(ends.len() >= 8, "{} orders only", ends.len());
            for end in ends {
                let [a, b] = &end.sides;
                assert!(
                    a.own != b.own && a.rings == b.own && b.rings == a.own,
                    "{keys:?} {keeps:?}: own {}/{} rings {}/{}",
                    a.own,
                    b.own,
                    a.rings,
                    b.rings
                );
                assert!(!a.held && !b.held, "a call left held");
            }
        }
    }
}

/// The same world without the rule on either side, so the test above is known to be able to
/// fail: both calls can end with nobody rung.
#[test]
fn without_the_rule_an_interleaving_leaves_no_call() {
    assert!(ends([false, false], ["a", "b"], false)
        .iter()
        .any(|end| end.sides.iter().all(|side| !side.own && !side.rings)));
}
