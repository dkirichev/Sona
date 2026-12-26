//! A file, a picture or a voice message that answers another one, against clients already in the
//! field: they read it as they read any file, without the quote; and one that answers nothing is
//! byte for byte what they send.

use serde::{Deserialize, Serialize};

use super::ChatPayload;
use crate::{AttachmentRef, ReplyRef};

/// A file and its reference as v0.1.75 shipped them (238cfe4d): same tag, same renaming, same
/// fields, no `deny_unknown_fields`. **Frozen: they stand for the installed clients.**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ChatPayloadV0175 {
    File {
        attachment: AttachmentRefV0175,
        #[serde(default)]
        from: String,
        #[serde(default)]
        expire_secs: Option<u64>,
        #[serde(default)]
        fwd: bool,
    },
    GroupFile {
        group_id: String,
        attachment: AttachmentRefV0175,
        ts: u64,
        #[serde(default)]
        expire_secs: Option<u64>,
        #[serde(default)]
        fwd: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct AttachmentRefV0175 {
    blob_id: String,
    key: String,
    filename: String,
    size: usize,
    content_hash: String,
    ts: u64,
    #[serde(default)]
    voice: bool,
    #[serde(default)]
    duration_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caption: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    peaks: Vec<u8>,
}

fn voice(reply: Option<ReplyRef>) -> AttachmentRef {
    let said = r#"{"blob_id":"b","key":"k","filename":"voice-1.ogg","size":9,"content_hash":"h",
        "ts":7,"voice":true,"duration_secs":3,"peaks":[1,2]}"#;
    AttachmentRef {
        reply,
        ..serde_json::from_str(said).unwrap()
    }
}

fn both(reply: Option<ReplyRef>) -> [ChatPayload; 2] {
    [
        ChatPayload::File {
            attachment: voice(reply.clone()),
            from: "alice".into(),
            expire_secs: Some(0),
            fwd: false,
        },
        ChatPayload::GroupFile {
            group_id: "g".into(),
            attachment: voice(reply),
            ts: 7,
            expire_secs: Some(0),
            fwd: false,
            after: None,
            epoch: None,
        },
    ]
}

#[test]
fn an_answer_is_a_file_like_any_other_to_a_v0_1_75_client() {
    let reply = ReplyRef {
        msg_id: "m1".into(),
        preview: "where are you?".into(),
    };
    for (answer, plain) in both(Some(reply.clone())).iter().zip(both(None)) {
        let sent = serde_json::to_string(answer).unwrap();
        let read: ChatPayloadV0175 = serde_json::from_str(&sent).expect("an old client reads it");
        // What it makes of one that answers nothing is the same, and that is its own bytes.
        let plain = serde_json::to_string(&plain).unwrap();
        assert_eq!(read, serde_json::from_str(&plain).unwrap());
        assert_eq!(serde_json::to_string(&read).unwrap(), plain);
        // We read the answer, and theirs as one that answers nothing.
        for (json, want) in [(&sent, Some(&reply)), (&plain, None)] {
            let (ChatPayload::File { attachment, .. } | ChatPayload::GroupFile { attachment, .. }) =
                serde_json::from_str(json).unwrap()
            else {
                panic!("not a file: {json}")
            };
            assert_eq!(attachment.reply.as_ref(), want);
        }
    }
}
