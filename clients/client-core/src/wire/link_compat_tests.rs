//! Linking between this build and clients already in the field: what v0.1.75 reads of a link code
//! and of a request for the chats, and what its own say here.

use serde::{Deserialize, Serialize};

use super::ChatPayload;
use crate::multidevice::LinkRequest;

/// The request as v0.1.75 shipped it. **Frozen — it stands for the installed clients.**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ChatPayloadV0175 {
    SyncRequest {
        provisioning_id: String,
        link_secret_b64: String,
    },
}

/// The link code as v0.1.75 shipped it (frozen; the record as it is).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LinkRequestV0175 {
    device_id: String,
    record: serde_json::Value,
    link_secret_b64: String,
    provisioning_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attest_id: Option<String>,
}

fn request(shown: Option<&str>, since: Option<u64>) -> ChatPayload {
    ChatPayload::SyncRequest {
        provisioning_id: "p".into(),
        link_secret_b64: "s".into(),
        shown: shown.map(Into::into),
        since,
    }
}

#[test]
fn a_v0_1_75_primary_reads_a_request_for_the_chats() {
    let old = ChatPayloadV0175::SyncRequest {
        provisioning_id: "p".into(),
        link_secret_b64: "s".into(),
    };
    for sent in [request(Some("k"), Some(7)), request(Some(""), None)] {
        let wire = serde_json::to_string(&sent).unwrap();
        assert_eq!(
            serde_json::from_str::<ChatPayloadV0175>(&wire).unwrap(),
            old
        );
    }
    // Its own is one that takes no parts, and shows nothing.
    let wire = serde_json::to_string(&old).unwrap();
    assert_eq!(serde_json::to_string(&request(None, None)).unwrap(), wire);
    let read: ChatPayload = serde_json::from_str(&wire).unwrap();
    assert!(matches!(
        read,
        ChatPayload::SyncRequest {
            shown: None,
            since: None,
            ..
        }
    ));
}

#[test]
fn a_link_code_reads_across_versions() {
    let device = crypto_core::create_account_with_username("alice", "Alice-Password-123!");
    let (device, _) = device.unwrap();
    let hash = device.identity_hash().as_str().to_string();
    let new = LinkRequest {
        device_id: "d".repeat(32),
        record: device.device_record(&hash, &"d".repeat(32), 1),
        link_secret_b64: "s".into(),
        provisioning_id: "p".repeat(32),
        attest_id: None,
        parts: 1,
    };
    assert!(new.takes_parts());
    let wire = serde_json::to_string(&new).unwrap();
    let old: LinkRequestV0175 = serde_json::from_str(&wire).unwrap();
    assert_eq!(old.provisioning_id, new.provisioning_id);
    let back: LinkRequest = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    assert!(!back.takes_parts());
    // A device that takes no parts has the code it always had.
    let same = serde_json::to_string(&back).unwrap();
    assert!(!same.contains("parts"));
}
