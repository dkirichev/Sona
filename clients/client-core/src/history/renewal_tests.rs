//! Whose device signs a group's list, and when (`renewal`): ann is the admin of a group with bob
//! and dana. `x` goes with the signing key `x/sig`.

use super::claims_tests::{learn, no_roster, own, roster};
use super::*;

fn member(name: &str, key: &str) -> GroupMember {
    GroupMember {
        username: name.into(),
        identity_key: key.into(),
    }
}

/// The history of the device `device` of ann, whose primary device has the key `account`.
fn anns(device: &str, account: &str) -> History {
    let mut h = History::new();
    if device != account {
        h.set_self_device("ann-linked", false);
    }
    h.set_self_keys(account, &format!("{account}/sig"));
    let group = GroupRecord {
        name: "walks".into(),
        members: vec![
            member("ann", "ann"),
            member("bob", "bob"),
            member("dana", "dana"),
        ],
        admin: Some(GroupAdmin {
            epoch_seq: 4,
            admin_key: "ann/sig".into(),
            admin_identity_key: "ann".into(),
            creator_admin_key: None,
        }),
        ..GroupRecord::default()
    };
    h.groups.insert("g".into(), group);
    learn(&mut h, "dana", &no_roster(0, own("0", "dana")));
    let ours = [own("0", "ann"), own("t", "tablet")];
    learn(&mut h, "ann", &roster(0, 0, &ours));
    h
}

fn changed(list: &NewList) -> Vec<GroupMember> {
    list.changed.iter().map(|c| c.member.clone()).collect()
}

fn due(h: &History, device: &str, name: &str) -> Option<NewList> {
    h.new_list("g", device, &format!("{device}/sig"), name)
}

fn renamed(h: &mut History, device: &str, name: &str, key: &str) {
    h.note_introduction(device, name);
    assert!(h.remember_name(name, &no_roster(0, own("0", key)).0));
}

/// One list for all that changed, and nothing to sign once it is signed; also after a restart.
#[test]
fn the_admins_device_signs_the_names_of_now_once() {
    let mut h = anns("ann", "ann");
    assert_eq!(due(&h, "ann", "ann"), None);
    renamed(&mut h, "dana", "danae", "dana");
    learn(&mut h, "bob", &no_roster(0, own("0", "bob")));
    renamed(&mut h, "bob", "bobby", "bob");
    let mut h: History = serde_json::from_value(serde_json::to_value(&h).unwrap()).unwrap();
    let list = due(&h, "ann", "ann").unwrap();
    let (bobby, danae) = (member("bobby", "bob"), member("danae", "dana"));
    let all = vec![member("ann", "ann"), bobby.clone(), danae.clone()];
    assert_eq!(list.members, all);
    assert_eq!(changed(&list), [bobby, danae]);
    // With what is known of their keys, for the question whether they are theirs still.
    let question = h.key_change("danae", "dana", "laptop").unwrap();
    assert_eq!(question.signer.as_deref(), Some("dana/sig"));
    assert!(question.bound);
    assert_eq!(list.changed[1].moved_to("laptop"), question);
    assert_eq!(list.hands_over, None);
    // Not while a call of the group runs here.
    h.hold_names(&["g"]);
    assert_eq!(due(&h, "ann", "ann"), None);
    h.hold_names(&[]);
    // Signed (as adopting it leaves the group).
    let g = h.groups.get_mut("g").unwrap();
    g.listed_as.clear();
    assert_eq!(due(&h, "ann", "ann"), None);
}

/// Nobody else signs it: not a member, not another device of the admin's.
#[test]
fn only_the_device_with_the_admins_key_signs() {
    let mut h = anns("tablet", "ann");
    renamed(&mut h, "dana", "danae", "dana");
    assert_eq!(due(&h, "tablet", "ann"), None);
    assert_eq!(
        h.admin_key("g", "tablet", "tablet/sig", "ann"),
        AdminKey::OnPrimary
    );
    let bobs = h.admin_key("g", "bob", "bob/sig", "bob");
    assert_eq!(
        bobs,
        AdminKey::OnPrimary,
        "(his history would not say ann is him)"
    );
    let mut left = anns("ann", "ann");
    renamed(&mut left, "dana", "danae", "dana");
    left.set_group_left("g", true);
    assert_eq!(due(&left, "ann", "ann"), None);
}

/// The admin changes their own name.
#[test]
fn the_admin_who_changed_their_name_signs_a_list_with_it() {
    let mut h = anns("ann", "ann");
    h.note_own_name("anna");
    let list = due(&h, "ann", "anna").unwrap();
    assert_eq!(changed(&list), [member("anna", "ann")]);
    assert_eq!(list.members.len(), 3);
}

/// A member's name and key both changed: the list has both, or the name would not lead to the
/// key it has. A key that changed alone is no reason for a new list.
#[test]
fn a_new_name_brings_the_key_it_is_bound_to() {
    let mut h = anns("ann", "ann");
    let phone_and_laptop = [own("0", "dana"), own("d1", "laptop")];
    learn(&mut h, "dana", &roster(0, 0, &phone_and_laptop));
    let moved = [own("0", "laptop"), own("d2", "dana")];
    learn(&mut h, "dana", &roster(1, 1, &moved));
    h.note_handed_on("dana", "laptop");
    assert_eq!(due(&h, "ann", "ann"), None);
    renamed(&mut h, "laptop", "danae", "laptop");
    let list = due(&h, "ann", "ann").unwrap();
    assert_eq!(changed(&list), [member("danae", "laptop")]);
    assert_eq!(list.members[2], member("danae", "laptop"));
    // A list signed for another reason goes on with what the last one says: the new name without
    // the new key would lead nowhere.
    let shown = h.group("g").unwrap().members.clone();
    let as_before = h.as_signed("g", &[shown.as_slice(), &[member("eli", "eli")]].concat());
    assert_eq!(
        as_before[2..],
        [member("dana", "dana"), member("eli", "eli")]
    );
    // Whoever is to be the admin is named with the key they have.
    let (members, admin) = h.with_present_key(&as_before, &shown[2]);
    assert_eq!(admin, member("danae", "laptop"));
    assert_eq!(members[2..], [admin, member("eli", "eli")]);
    // Listed under both keys: that is for the admin to put right.
    let g = h.groups.get_mut("g").unwrap();
    g.members.push(member("danae", "laptop"));
    assert_eq!(due(&h, "ann", "ann"), None);
}

/// The admin's primary role moved to a tablet: the phone, which has the key that signs, signs the
/// account in with the tablet's key. The tablet knows it has to wait for that, and who for.
#[test]
fn the_earlier_primary_hands_the_group_over() {
    let moved = roster(1, 1, &[own("0", "tablet"), own("p", "ann")]);
    let mut phone = anns("ann", "ann");
    assert_eq!(due(&phone, "ann", "ann"), None);
    phone.set_self_device("p", false);
    learn(&mut phone, "ann", &moved);
    phone.adopt_self(&moved.0);
    let list = due(&phone, "ann", "ann").unwrap();
    assert_eq!(list.hands_over, Some(member("ann", "tablet")));
    let all = [
        member("ann", "tablet"),
        member("bob", "bob"),
        member("dana", "dana"),
    ];
    assert_eq!(list.members, all);
    assert!(list.changed.is_empty() && list.was_account);
    assert_eq!(
        phone.admin_key("g", "ann", "ann/sig", "ann"),
        AdminKey::Here
    );

    let mut tablet = anns("tablet", "ann");
    learn(&mut tablet, "ann", &moved);
    tablet.set_self_device(kt_log::PRIMARY_DEVICE_ID, true);
    tablet.set_self_keys("tablet", "tablet/sig");
    let where_is = |h: &History| h.admin_key("g", "tablet", "tablet/sig", "ann");
    assert_eq!(where_is(&tablet), AdminKey::OnEarlier);
    assert_eq!(due(&tablet, "tablet", "ann"), None);
    assert_eq!(tablet.groups_run_by("ann"), ["walks"]);
    // The phone is unlinked before it did.
    learn(&mut tablet, "ann", &roster(1, 2, &[own("0", "tablet")]));
    assert_eq!(where_is(&tablet), AdminKey::Gone);
    // It moved before anything here kept that: our name on the list says so.
    tablet.handed_on.clear();
    assert_eq!(where_is(&tablet), AdminKey::Gone);
}

/// The group was made on a linked device, which never was the primary: it stays with it, also when
/// the account's own primary would like to know where it is changed.
#[test]
fn a_group_made_on_a_linked_device_stays_there() {
    let mut h = anns("tablet", "ann");
    let g = h.groups.get_mut("g").unwrap();
    let admin = g.admin.as_mut().unwrap();
    admin.admin_key = "tablet/sig".into();
    admin.admin_identity_key = "tablet".into();
    g.members[0].identity_key = "tablet".into();
    let mut phone = h.clone();
    // Nothing here says that the tablet was the primary once: it is asked.
    assert!(!due(&h, "tablet", "ann").unwrap().was_account);
    h.note_never_primary();
    assert_eq!(due(&h, "tablet", "ann"), None);
    renamed(&mut h, "dana", "danae", "dana");
    let list = due(&h, "tablet", "ann").unwrap();
    assert_eq!(list.hands_over, None);
    assert_eq!(list.members[0], member("ann", "tablet"));

    phone.set_self_device(kt_log::PRIMARY_DEVICE_ID, true);
    let key = phone.admin_key("g", "ann", "ann/sig", "ann");
    assert_eq!(key, AdminKey::OnLinked);
}

/// The group is somebody else's.
#[test]
fn a_group_of_another_admin_is_none_of_ours() {
    let mut h = anns("ann", "ann");
    let admin = h.groups.get_mut("g").unwrap().admin.as_mut().unwrap();
    admin.admin_key = "bob/sig".into();
    admin.admin_identity_key = "bob".into();
    renamed(&mut h, "dana", "danae", "dana");
    assert_eq!(due(&h, "ann", "ann"), None);
    let key = h.admin_key("g", "ann", "ann/sig", "ann");
    assert_eq!(key, AdminKey::Elsewhere);
    assert_eq!(
        h.admin_key("nothing", "ann", "ann/sig", "ann"),
        AdminKey::Elsewhere
    );
}
