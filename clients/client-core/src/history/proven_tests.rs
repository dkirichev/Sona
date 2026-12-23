//! Key pairs that came with a proof (`proven`), and what they decide (`claims`). Bob's history;
//! a key `x` goes with the signing key `x/sig`, max's is `max/sig`.

use super::claims_tests::*;
use super::proven::PROVEN_KEPT;
use super::*;
use crate::multidevice::{ResolvedDevices, RosterUpdate};

/// `found`, with a proof for each of `keys`.
fn vouched(
    mut found: (ResolvedDevices, RosterUpdate),
    keys: &[&str],
) -> (ResolvedDevices, RosterUpdate) {
    found.0.proven = keys.iter().map(|key| pair(key)).collect();
    found
}

fn pair(key: &str) -> (String, String) {
    (key.to_string(), format!("{key}/sig"))
}

fn carol_and_laptop() -> (ResolvedDevices, RosterUpdate) {
    let both = [own("0", "carol"), own("c1", "carol-laptop")];
    vouched(roster(0, 0, &both), &["carol", "carol-laptop"])
}

/// Bob, who has met nobody.
fn alone() -> History {
    let mut h = History::new();
    h.know_this_device("bob", "bob/sig");
    h
}

#[test]
fn a_pair_that_contradicts_a_proof_is_not_believed() {
    for before in [false, true] {
        let mut h = alone();
        if before {
            learn(&mut h, "max", &mispaired_on("carol"));
        }
        learn(&mut h, "carol", &carol_and_laptop());
        if !before {
            // The keys published for the name do not belong together, whoever's name it is.
            let (found, update) = mispaired_on("carol");
            let refused = h.apply_resolved("max", &found, &update);
            assert!(matches!(refused, Err(PinRefused::OtherSigner { .. })));
        }
        assert_eq!(h.attribute_device("max-phone"), "max-phone");
        assert_eq!(h.attribute_device("carol-laptop"), "carol");
        // Nor is carol's laptop his because he lists it.
        let lists = roster(
            1,
            0,
            &[
                device("0", "max", "max/sig"),
                mispaired("m1", "carol-laptop"),
            ],
        );
        learn(&mut h, "max", &lists);
        assert_eq!(h.attribute_device("carol-laptop"), "carol");
    }
}

/// A roster whose keys are vouched for needs nothing else: no name is asked for first, and
/// nothing its devices send waits.
#[test]
fn a_pair_with_a_proof_needs_nothing_else() {
    let mut h = bobs();
    group(&mut h, "g", &[("bob", "bob"), ("carol", "carol")]);
    // The change of name was missed, and bob never looked the old one up.
    learn(&mut h, "caz", &carol_and_laptop());
    assert_eq!(h.names_to_settle(), Vec::<String>::new());
    assert!(!h.device_unsettled("caz", "carol-laptop"));
    h.apply(&text("carol-laptop", "caz", "hi"));
    assert_eq!(bodies(&h, "carol"), ["hi"]);
    assert_eq!(h.group_sender("g", "carol-laptop"), "carol");
}

/// A name that was seen with keys that do not belong together is not lost to the holder of its
/// key: what they vouch for replaces it.
#[test]
fn a_proof_replaces_a_pair_seen_before_it() {
    let mut h = alone();
    h.pin_contact("carol", "carol", false);
    learn(&mut h, "carol", &no_roster(0, mispaired("0", "carol")));
    let back = no_roster(1, own("0", "carol"));
    assert!(h.apply_resolved("carol", &back.0, &back.1).is_err());
    let back = vouched(back, &["carol"]);
    assert_eq!(h.apply_resolved("carol", &back.0, &back.1), Ok(()));
    assert_eq!(h.name_leads_to("carol"), Some("carol"));
    assert!(!h.roster_disputed("carol"));
}

/// A contact's own account is not somebody's device, whatever is vouched for its keys.
#[test]
fn a_contacts_account_is_not_another_accounts_device() {
    let mut h = bobs();
    learn(&mut h, "carol", &carol_and_laptop());
    let lists = roster(0, 0, &[device("0", "max", "max/sig"), own("c7", "carol")]);
    learn(&mut h, "max", &vouched(lists, &["carol"]));
    assert_eq!(h.attribute_device("carol"), "carol");
}

#[test]
fn proven_pairs_are_kept_handed_on_and_bounded() {
    let mut h = bobs();
    learn(&mut h, "carol", &carol_and_laptop());
    let refuses = |h: &mut History| {
        let (found, update) = mispaired_on("carol");
        h.apply_resolved("somebody", &found, &update).is_err()
    };
    assert!(refuses(&mut reopened(&h, false)));
    let mut linked = alone();
    linked.merge_from(&History::import_plaintext(&h.export_plaintext()).unwrap());
    assert!(refuses(&mut linked));
    let fresh = serde_json::to_value(History::new()).unwrap();
    assert!(fresh.get("proven").is_none(), "no room taken while empty");

    // Strangers' go before a contact's.
    let strangers: Vec<_> = (0..2 * PROVEN_KEPT)
        .map(|n| pair(&format!("k{n}")))
        .collect();
    h.note_proven(&strangers);
    assert_eq!(h.proven.len(), PROVEN_KEPT);
    assert!(refuses(&mut h));
}
