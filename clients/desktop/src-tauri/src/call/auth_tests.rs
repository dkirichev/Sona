//! Who a device may speak for in a group call, after our own primary role moved.

use super::auth::{verified_group_coordinator, verified_group_member};
use client_core::history::{GroupRecord, RosterDevice};
use client_core::multidevice::{ResolvedDevices, RosterUpdate};
use client_core::{GroupMember, History};

/// A verified resolve of our account: `(device id, key)`, the first the primary.
fn ours(binding_seq: u64, seq: u64, devices: &[(&str, &str)]) -> (ResolvedDevices, RosterUpdate) {
    let devices: Vec<RosterDevice> = devices
        .iter()
        .map(|(id, key)| RosterDevice {
            device_id: (*id).into(),
            identity_key: (*key).into(),
            signing_key: format!("{key}-signs"),
        })
        .collect();
    let primary_key = devices[0].identity_key.clone();
    let resolved = ResolvedDevices {
        primary_key: primary_key.clone(),
        roster_seq: Some(seq),
        devices: devices.clone(),
        proven: Vec::new(),
    };
    let update = RosterUpdate::Verified {
        binding_seq,
        seq,
        primary_key,
        devices,
    };
    (resolved, update)
}

/// The group's list has our phone's key, and our laptop is the account's primary now. A call
/// the phone starts names it as the coordinator in what the members send back (their pairs'
/// offers, their leaves), which the phone checks here: it is still a member, and its own call's
/// coordinator.
#[tokio::test]
async fn a_group_call_started_on_our_old_primary_is_still_ours() {
    let (client, _asked) = crate::call::test_relay::room_recorder();
    let member = |name: &str, key: &str| GroupMember {
        username: name.into(),
        identity_key: key.into(),
    };
    let group = GroupRecord {
        members: vec![member("bob", "phone"), member("carol", "carol")],
        ..GroupRecord::default()
    };
    let linked = "b0".repeat(16);
    let mut h = History::new();
    h.know_this_device("phone", "phone-signs");
    for (found, phone_is) in [
        (ours(0, 0, &[("0", "phone"), (&linked, "laptop")]), "0"),
        (ours(1, 1, &[("0", "laptop"), (&linked, "phone")]), &linked),
    ] {
        h.apply_resolved("bob", &found.0, &found.1).unwrap();
        h.set_self_device(phone_is, phone_is == "0");
        h.adopt_self(&found.0);
        let mailbox = client.device_mailbox("bob", phone_is).unwrap();
        assert!(verified_group_member(&h, &group, "phone"), "{phone_is}");
        assert!(
            verified_group_coordinator(&client, &h, &group, "bob", "phone", phone_is, &mailbox),
            "{phone_is}"
        );
    }
}
