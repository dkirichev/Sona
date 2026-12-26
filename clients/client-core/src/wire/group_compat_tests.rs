//! What is done to a group between this build and clients already in the field: v0.1.75 reads a
//! change that says when it was made, a leave that says with which list, and a list with something
//! beside it; and what it sends reads here as saying nothing of that.

use kt_log::GroupEpoch;
use serde::{Deserialize, Serialize};

use super::ChatPayload;
use crate::history::{Beside, EditedAt, SetTimes};

/// These as v0.1.75 shipped them. **Frozen — it stands for the installed clients.**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
#[allow(clippy::enum_variant_names)] // they are the names on the wire
enum ChatPayloadV0175 {
    GroupRoster {
        epoch: GroupEpoch,
        name: String,
        #[serde(default)]
        disappearing_secs: Option<u64>,
        #[serde(default)]
        avatar: Option<String>,
    },
    GroupRename {
        group_id: String,
        name: String,
    },
    GroupLeave {
        group_id: String,
    },
    GroupTimer {
        group_id: String,
        secs: Option<u64>,
    },
    GroupAvatar {
        group_id: String,
        avatar: Option<String>,
    },
    GroupPinMsg {
        group_id: String,
        msg_id: String,
        pin: bool,
    },
}

fn epoch() -> GroupEpoch {
    GroupEpoch::next(
        3,
        "g".into(),
        vec![kt_log::GroupMemberEntry {
            username: "ann".into(),
            identity_key: "ann-key".into(),
        }],
        "signs".into(),
        "ann-key".into(),
        "signs".into(),
        7,
        |_| "signed".into(),
    )
}

/// All six, with what is new in this build or without it.
fn ours(new: bool) -> [ChatPayload; 6] {
    let id = || "g".to_string();
    let at = new.then_some(7);
    let set = EditedAt {
        at: 7,
        by: "ann-key".into(),
    };
    let beside = Beside {
        since: vec![2],
        set: SetTimes {
            name: Some(set),
            ..Default::default()
        },
    };
    [
        ChatPayload::GroupRoster {
            epoch: epoch(),
            name: "walks".into(),
            disappearing_secs: Some(60),
            avatar: None,
            beside: new.then_some(beside),
        },
        ChatPayload::GroupRename {
            group_id: id(),
            name: "walks".into(),
            at,
        },
        ChatPayload::GroupLeave {
            group_id: id(),
            epoch: at,
        },
        ChatPayload::GroupTimer {
            group_id: id(),
            secs: Some(60),
            at,
        },
        ChatPayload::GroupAvatar {
            group_id: id(),
            avatar: Some("a".into()),
            at,
        },
        ChatPayload::GroupPinMsg {
            group_id: id(),
            msg_id: "m".into(),
            pin: true,
            at,
        },
    ]
}

fn frozen() -> [ChatPayloadV0175; 6] {
    let id = || "g".to_string();
    [
        ChatPayloadV0175::GroupRoster {
            epoch: epoch(),
            name: "walks".into(),
            disappearing_secs: Some(60),
            avatar: None,
        },
        ChatPayloadV0175::GroupRename {
            group_id: id(),
            name: "walks".into(),
        },
        ChatPayloadV0175::GroupLeave { group_id: id() },
        ChatPayloadV0175::GroupTimer {
            group_id: id(),
            secs: Some(60),
        },
        ChatPayloadV0175::GroupAvatar {
            group_id: id(),
            avatar: Some("a".into()),
        },
        ChatPayloadV0175::GroupPinMsg {
            group_id: id(),
            msg_id: "m".into(),
            pin: true,
        },
    ]
}

#[test]
fn a_v0_1_75_device_reads_what_this_build_does_to_a_group() {
    for (sent, read) in ours(true).iter().zip(frozen()) {
        let wire = serde_json::to_string(sent).unwrap();
        let theirs: ChatPayloadV0175 = serde_json::from_str(&wire).unwrap();
        assert_eq!(theirs, read, "{wire}");
        // And the new parts are there.
        let shorter = serde_json::to_string(&read).unwrap();
        assert!(wire.len() > shorter.len(), "{wire}");
    }
}

#[test]
fn what_a_v0_1_75_device_does_to_a_group_says_nothing_of_when() {
    for (sent, same) in frozen().iter().zip(ours(false)) {
        let wire = serde_json::to_string(sent).unwrap();
        let read: ChatPayload = serde_json::from_str(&wire).unwrap();
        let same = serde_json::to_string(&same).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), same);
        // Nothing is written of what is not said.
        assert_eq!(same, wire);
    }
}
