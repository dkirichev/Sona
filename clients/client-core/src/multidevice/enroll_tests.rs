//! Which list of our devices the next one is made of.

use crypto_core::create_account_with_username;

use super::*;

const PASSWORD: &str = "Alice-Password-123!";

struct Us {
    client: Client,
    primary: Account,
    history: History,
}

fn us() -> Us {
    let (primary, _) = create_account_with_username("alice", PASSWORD).unwrap();
    let mut history = History::new();
    let ratchet = primary.ratchet_ref();
    history.set_self_keys(&ratchet.identity_key(), &ratchet.signing_key());
    let client = Client::new("http://127.0.0.1:9", "ws://127.0.0.1:9", "");
    Us {
        client,
        primary,
        history,
    }
}

impl Us {
    fn new_device(&self) -> LinkRequest {
        let (device, _) = create_account_with_username("alice", PASSWORD).unwrap();
        self.client.create_link_request(&device)
    }

    /// The device of `req`, on top of what is listed.
    fn add(&self, listed: Option<KtRosterEntry>, req: &LinkRequest) -> Result<NextList> {
        self.client
            .with_device(&self.primary, &self.history, of(listed), req)
    }

    fn ids(&self) -> Vec<String> {
        let pin = self.history.pinned_roster("alice").unwrap();
        pin.devices.iter().map(|d| d.device_id.clone()).collect()
    }
}

fn of(roster: Option<KtRosterEntry>) -> Listed {
    Listed { roster, keys: None }
}

#[test]
fn the_next_list_is_made_of_our_own_and_of_no_other() {
    let mut us = us();
    let (phone, tablet) = (us.new_device(), us.new_device());
    let mut first = us.add(None, &phone).unwrap();
    us.client.adopt_list(&us.primary, &mut us.history, &first);
    assert_eq!(us.ids(), ["0", &phone.device_id]);
    let first = first.roster.take().unwrap();

    // The same, with a device in it that nobody added here: another number, another signature.
    let (other, _) = create_account_with_username("alice", PASSWORD).unwrap();
    let hash = us.primary.identity_hash().as_str().to_string();
    let mut devices = first.devices.clone();
    devices.push(other.device_record(&hash, &"e".repeat(32), 1));
    let not_ours = other.kt_roster_entry(first.seq + 1, devices.clone(), 1);
    let changed = KtRosterEntry {
        devices,
        ..first.clone()
    };
    for list in [not_ours, changed] {
        assert!(us.add(Some(list.clone()), &tablet).is_err());
        let without =
            us.client
                .without_device(&us.primary, &us.history, of(Some(list)), &phone.device_id);
        assert!(without.is_err());
    }

    let mut second = us.add(Some(first.clone()), &tablet).unwrap();
    us.client.adopt_list(&us.primary, &mut us.history, &second);
    let second = second.roster.take().unwrap();
    assert_eq!((second.seq, second.devices.len()), (1, 3));
    let without = |list| {
        us.client
            .without_device(&us.primary, &us.history, of(list), &phone.device_id)
    };
    let third = without(Some(second)).unwrap();
    us.client.adopt_list(&us.primary, &mut us.history, &third);
    assert_eq!(us.ids(), ["0", &tablet.device_id]);
    // One from before, or none at all: a device that was removed would be there again, one that is
    // there be gone.
    for older in [Some(first), None] {
        let refused = us.add(older, &us.new_device());
        assert!(matches!(refused, Err(ClientError::RosterRollback(_))));
    }
}

/// The name belonged to somebody before, whose list is the last one there is.
#[test]
fn whoever_takes_a_name_over_begins_a_list_of_their_own() {
    let (before, us) = (us(), us());
    let theirs = before.add(None, &before.new_device()).unwrap();
    let req = us.new_device();
    let ours = us.add(theirs.roster, &req).unwrap().roster.unwrap();
    assert_eq!(ours.seq, 0);
    let ids: Vec<_> = ours.devices.iter().map(|d| d.device_id.as_str()).collect();
    assert_eq!(ids, ["0", &req.device_id]);
}
