use crypto_core::ratchet::RatchetEngine;

use super::*;

const HASH: &str = "ab";

fn claim(who: &RatchetEngine) -> KtEntry {
    KtEntry::new_claim(
        HASH.into(),
        who.identity_key(),
        who.signing_key(),
        100,
        |p| who.sign(p),
    )
}

/// `before`'s holder hands the name on to `to` (or gives it up, `released`).
fn hand_on(
    before: &KtEntry,
    holder: &RatchetEngine,
    to: &RatchetEngine,
    released: bool,
) -> KtEntry {
    KtEntry::new_rotation(
        before.seq + 1,
        HASH.into(),
        to.identity_key(),
        to.signing_key(),
        holder.signing_key(),
        before.timestamp + 1,
        released,
        |p| holder.sign(p),
    )
}

fn take_over(before: &KtEntry, who: &RatchetEngine) -> KtEntry {
    KtEntry::new_reclaim(
        before.seq + 1,
        HASH.into(),
        who.identity_key(),
        who.signing_key(),
        before.timestamp + 1,
        |p| who.sign(p),
    )
}

fn served(entries: &[KtEntry]) -> ServedChain {
    ServedChain {
        entries: entries.to_vec(),
        roster: None,
        key_proofs: Vec::new(),
    }
}

/// Whether they lead from `from` to the last of them, and if so, to the same owner.
fn followed(entries: &[KtEntry], from: &RatchetEngine) -> std::result::Result<bool, &'static str> {
    served(entries)
        .follow(HASH, &from.identity_key(), entries.last().unwrap())
        .map(|way| way.same_owner())
}

#[test]
fn a_primary_that_moved_is_the_same_owner_and_a_takeover_is_not() {
    let (phone, laptop, tablet) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let first = claim(&phone);
    assert_eq!(followed(std::slice::from_ref(&first), &phone), Ok(true));
    let second = hand_on(&first, &phone, &laptop, false);
    let third = hand_on(&second, &laptop, &tablet, false);
    let moved = [first.clone(), second, third];
    assert_eq!(followed(&moved, &phone), Ok(true));
    assert_eq!(followed(&moved[1..], &laptop), Ok(true));

    let given_up = hand_on(&first, &phone, &phone, true);
    let taken = take_over(&given_up, &laptop);
    let on = hand_on(&taken, &laptop, &tablet, false);
    assert_eq!(
        followed(&[given_up.clone(), taken.clone(), on], &phone),
        Ok(false)
    );
    assert_eq!(followed(&[given_up, taken], &phone), Ok(false));
}

#[test]
fn a_chain_with_anything_out_of_place_is_refused() {
    let (phone, laptop, other) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let first = claim(&phone);
    let second = hand_on(&first, &phone, &laptop, false);
    let good = [first.clone(), second.clone()];
    assert_eq!(followed(&good, &phone), Ok(true));

    // It starts elsewhere, or ends elsewhere than the binding in force.
    assert!(followed(&good, &laptop).is_err());
    let from = phone.identity_key();
    assert!(served(&good).follow(HASH, &from, &first).is_err());
    assert!(served(&[]).follow(HASH, &from, &first).is_err());
    // Another name's.
    assert!(served(&good).follow("cd", &from, &second).is_err());
    // A step nobody signed, one its maker signed for themselves, and a claim to a name that
    // was not given up.
    let mut unsigned = second.clone();
    unsigned.identity_key = other.identity_key();
    assert!(followed(&[first.clone(), unsigned], &phone).is_err());
    let by_other = hand_on(&first, &other, &laptop, false);
    assert!(followed(&[first.clone(), by_other], &phone).is_err());
    assert!(followed(&[first.clone(), take_over(&first, &other)], &phone).is_err());
    // A gap: the takeover left out of the middle.
    let given_up = hand_on(&first, &phone, &phone, true);
    let taken = take_over(&given_up, &other);
    let on = hand_on(&taken, &other, &laptop, false);
    assert!(followed(&[given_up.clone(), on.clone()], &phone).is_err());
    assert_eq!(followed(&[given_up.clone(), taken, on], &phone), Ok(false));
    // More than any relay serves.
    let mut long = vec![first];
    while long.len() <= kt_log::MAX_KEY_CHAIN {
        long.push(hand_on(long.last().unwrap(), &phone, &phone, false));
    }
    assert!(followed(&long, &phone).is_err());
    assert_eq!(followed(&long[1..], &phone), Ok(true));
}

/// What a key's holder vouches for decides where its way starts.
#[test]
fn a_chain_that_starts_against_the_keys_proof_is_refused() {
    let (phone, other) = (RatchetEngine::new(), RatchetEngine::new());
    let start = KtEntry::new_claim(
        HASH.into(),
        phone.identity_key(),
        other.signing_key(),
        100,
        |p| other.sign(p),
    );
    let entries = [start.clone(), hand_on(&start, &other, &other, false)];
    let mut chain = served(&entries);
    chain.key_proofs = vec![phone.key_proof().unwrap()];
    assert!(chain
        .follow(HASH, &phone.identity_key(), &entries[1])
        .is_err());
}

/// A linked device's key starts where a roster of that account lists it.
#[test]
fn a_linked_device_leads_to_where_its_account_went() {
    use kt_log::{DeviceRecord, PRIMARY_DEVICE_ID};
    let (phone, laptop, zoe) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let record = |id: &str, e: &RatchetEngine| {
        let keys = (e.identity_key(), e.signing_key());
        DeviceRecord::new(HASH, id.into(), keys.0, keys.1, 100, |p| e.sign(p))
    };
    let roster_of = |account: &RatchetEngine, linked: &[&RatchetEngine]| {
        let mut devices = vec![record(PRIMARY_DEVICE_ID, account)];
        devices.extend(linked.iter().map(|e| record(&"0a".repeat(16), e)));
        KtRosterEntry::new(0, HASH.into(), devices, 100, |p| account.sign(p))
    };
    let first = claim(&phone);
    let given_up = hand_on(&first, &phone, &phone, true);
    let taken = take_over(&given_up, &zoe);
    let follow = |entries: &[KtEntry], roster: Option<KtRosterEntry>| {
        let mut chain = served(entries);
        chain.roster = roster;
        chain
            .follow(HASH, &laptop.identity_key(), entries.last().unwrap())
            .map(|way| way.same_owner())
    };
    let (here, gone) = (
        std::slice::from_ref(&first),
        [first.clone(), given_up, taken],
    );
    let lists = || Some(roster_of(&phone, &[&laptop]));
    assert_eq!(follow(here, lists()), Ok(true));
    assert_eq!(follow(&gone, lists()), Ok(false));
    // No roster, one without the key, one of another account.
    assert!(follow(here, None).is_err());
    assert!(follow(here, Some(roster_of(&phone, &[]))).is_err());
    assert!(follow(here, Some(roster_of(&zoe, &[&laptop]))).is_err());
}

#[test]
fn only_proofs_that_hold_for_a_named_key_count() {
    let (a, b, c) = (
        RatchetEngine::new(),
        RatchetEngine::new(),
        RatchetEngine::new(),
    );
    let (of_a, of_b, of_c) = (
        a.key_proof().unwrap(),
        b.key_proof().unwrap(),
        c.key_proof().unwrap(),
    );
    let (ka, kb) = (a.identity_key(), b.identity_key());
    let pair = |e: &RatchetEngine| (e.identity_key(), e.signing_key());

    let served = [of_a.clone(), of_b.clone(), of_c.clone()];
    assert_eq!(
        proven_pairs(&served, [ka.as_str(), kb.as_str(), ka.as_str()]),
        vec![pair(&a), pair(&b)],
        "each named key once, nothing about another"
    );
    let forged = KeyProof {
        signing_key: c.signing_key(),
        ..of_a.clone()
    };
    assert!(proven_pairs(&[forged], [ka.as_str()]).is_empty());
    let swapped = KeyProof {
        identity_key: ka.clone(),
        ..of_c
    };
    assert!(proven_pairs(&[swapped], [ka.as_str()]).is_empty());
    assert!(proven_pairs(&[], [ka.as_str()]).is_empty());
    // What the proof says is what counts, whatever signing key the answer itself names.
    assert_eq!(proven_pairs(&[of_a], [ka.as_str()]), vec![pair(&a)]);
}
