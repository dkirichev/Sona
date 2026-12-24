//! Edits and deletions between this build and clients already in the field: v0.1.73 reads what
//! says that every device was told (`from`), and what it sends reads here as saying nothing.

use serde::{Deserialize, Serialize};

use super::ChatPayload;
use crate::history::{Change, Upto};

/// The three as v0.1.73 shipped them. **Frozen — it stands for the installed clients.**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ChatPayloadV0173 {
    Edit { msg_id: String, body: String },
    DeleteMsg { msg_id: String },
    DeleteChat {},
}

fn new(from: &str) -> [ChatPayload; 3] {
    let from = from.to_string();
    [
        ChatPayload::Edit {
            msg_id: "m".into(),
            body: "b".into(),
            from: from.clone(),
            at: None,
        },
        ChatPayload::DeleteMsg {
            msg_id: "m".into(),
            from: from.clone(),
        },
        ChatPayload::DeleteChat { from, upto: None },
    ]
}

fn frozen() -> [ChatPayloadV0173; 3] {
    [
        ChatPayloadV0173::Edit {
            msg_id: "m".into(),
            body: "b".into(),
        },
        ChatPayloadV0173::DeleteMsg { msg_id: "m".into() },
        ChatPayloadV0173::DeleteChat {},
    ]
}

#[test]
fn a_v0_1_73_device_reads_edits_and_deletions_of_this_build() {
    for (sent, read) in new("alice").iter().zip(frozen()) {
        let wire = serde_json::to_string(sent).unwrap();
        assert!(wire.contains(r#""from":"alice""#));
        assert_eq!(
            serde_json::from_str::<ChatPayloadV0173>(&wire).unwrap(),
            read
        );
    }
}

#[test]
fn those_of_a_v0_1_73_device_say_nothing_of_the_others() {
    for (sent, same) in frozen().iter().zip(new("")) {
        let wire = serde_json::to_string(sent).unwrap();
        let read: ChatPayload = serde_json::from_str(&wire).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), wire);
        assert_eq!(serde_json::to_string(&same).unwrap(), wire);
    }
}

/// How far a chat is deleted is nothing v0.1.73 stumbles over: it deletes all it has.
#[test]
fn a_v0_1_73_device_reads_the_deletion_of_a_chat() {
    let upto = Upto {
        sent: vec!["a".into()],
        got: vec![],
        at: 7,
    };
    let sent = ChatPayload::DeleteChat {
        from: "alice".into(),
        upto: Some(upto),
    };
    let wire = serde_json::to_string(&sent).unwrap();
    assert!(wire.contains(r#""upto":{"sent":["a"],"at":7}"#));
    let read: ChatPayloadV0173 = serde_json::from_str(&wire).unwrap();
    assert_eq!(read, ChatPayloadV0173::DeleteChat {});
}

/// What our own devices tell each other is of a kind v0.1.73 does not know: it drops it unread,
/// which costs nothing else.
#[test]
fn a_v0_1_73_device_of_ours_does_not_read_what_ours_changed() {
    let told = ChatPayload::SelfChange {
        peer_key: "peer".into(),
        change: Change::delete("m"),
        theirs: false,
    };
    let wire = serde_json::to_string(&told).unwrap();
    assert_eq!(
        wire,
        r#"{"t":"self_change","peer_key":"peer","change":{"msg_id":"m"}}"#
    );
    assert!(serde_json::from_str::<ChatPayloadV0173>(&wire).is_err());
    assert!(serde_json::from_str::<ChatPayload>(&wire).is_ok());
}

/// An edit that says when it was made, as clients that know nothing of that read it: 1:1, in a
/// group, and among an account's own devices.
#[test]
fn an_older_client_reads_an_edit_that_says_when() {
    /// **Frozen: v0.1.74's.**
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "t", rename_all = "snake_case")]
    enum V0174 {
        Edit {
            msg_id: String,
            body: String,
            #[serde(default)]
            from: String,
        },
        GroupEdit {
            group_id: String,
            msg_id: String,
            body: String,
        },
        SelfChange {
            peer_key: String,
            change: ChangeV0174,
        },
    }
    #[derive(Debug, PartialEq, Deserialize)]
    struct ChangeV0174 {
        msg_id: Option<String>,
        body: Option<String>,
    }
    let (msg_id, body, at) = ("m".to_string(), "b".to_string(), Some(7));
    let (group_id, from) = ("g".to_string(), "alice".to_string());
    let change = Change {
        at,
        ..Change::edit("m", "b")
    };
    let peer_key = "peer".to_string();
    let sent = [
        ChatPayload::Edit {
            msg_id: msg_id.clone(),
            body: body.clone(),
            from: from.clone(),
            at,
        },
        ChatPayload::GroupEdit {
            group_id: group_id.clone(),
            msg_id: msg_id.clone(),
            body: body.clone(),
            at,
        },
        ChatPayload::SelfChange {
            peer_key: peer_key.clone(),
            change,
            theirs: false,
        },
    ];
    let read = sent.map(|sent| {
        let wire = serde_json::to_string(&sent).unwrap();
        assert!(wire.contains(r#""at":7"#));
        serde_json::from_str::<V0174>(&wire).unwrap()
    });
    let change = ChangeV0174 {
        msg_id: Some(msg_id.clone()),
        body: Some(body.clone()),
    };
    let want = [
        V0174::Edit {
            msg_id: msg_id.clone(),
            body: body.clone(),
            from,
        },
        V0174::GroupEdit {
            group_id,
            msg_id,
            body,
        },
        V0174::SelfChange { peer_key, change },
    ];
    assert_eq!(read, want);
}
