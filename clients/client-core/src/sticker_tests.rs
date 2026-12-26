//! A sticker on the wire: what installed clients make of it, what is made of a bad one, and
//! that the largest there can be fits a request to the relay in every payload.

use super::*;
use crate::{decode_frame, seal_payload_to, ChatPayload, Decoded, InboundEvent, ReplyRef};
use crypto_core::Account;

/// The payloads a sticker rides in, as v0.1.73 shipped them: same tag, same
/// renaming, same fields, no `deny_unknown_fields`. **Frozen: they stand for the installed
/// clients.**
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ChatPayloadV0173 {
    Text {
        body: String,
        ts: u64,
        #[serde(default)]
        from: String,
        #[serde(default)]
        reply: Option<ReplyRef>,
        #[serde(default)]
        expire_secs: Option<u64>,
        #[serde(default)]
        fwd: bool,
    },
    GroupText {
        group_id: String,
        body: String,
        ts: u64,
        #[serde(default)]
        expire_secs: Option<u64>,
        #[serde(default)]
        reply: Option<ReplyRef>,
        #[serde(default)]
        fwd: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    SelfText {
        peer_key: String,
        #[serde(default)]
        peer_username: String,
        msg_id: String,
        body: String,
        ts: u64,
        #[serde(default)]
        reply: Option<ReplyRef>,
        #[serde(default)]
        expire_secs: Option<u64>,
        #[serde(default)]
        fwd: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    ForwardIncoming {
        from_key: String,
        #[serde(default)]
        from_username: String,
        msg_id: String,
        body: String,
        ts: u64,
        #[serde(default)]
        reply: Option<ReplyRef>,
        #[serde(default)]
        attachment: Option<crate::AttachmentRef>,
        #[serde(default)]
        expire_secs: Option<u64>,
    },
}

/// A picture of `len` bytes. (Nothing on this path looks into it.)
fn picture(len: usize) -> Sticker {
    Sticker {
        w: 512,
        h: 384,
        webp: (0..len).map(|i| (i * 31 % 251) as u8).collect(),
    }
}

/// One of every payload that can carry a sticker, everything else in them as long as it gets.
fn payloads(sticker: Option<Sticker>) -> Vec<ChatPayload> {
    let id = || "f".repeat(32);
    let key = || "K".repeat(43);
    let name = || "ю".repeat(32); // 64 bytes, the longest a username may be
    let reply = Some(ReplyRef {
        msg_id: id(),
        // 80 characters that JSON writes in six bytes each, and the ellipsis.
        preview: "\u{1}".repeat(80) + "…",
    });
    let expire_secs = Some(604_800);
    vec![
        ChatPayload::Text {
            body: FALLBACK.into(),
            ts: 1_800_000_000,
            from: name(),
            reply: reply.clone(),
            expire_secs,
            fwd: false,
            sticker: sticker.clone(),
        },
        ChatPayload::GroupText {
            group_id: "a".repeat(64),
            body: FALLBACK.into(),
            ts: 1_800_000_000,
            expire_secs,
            reply: reply.clone(),
            fwd: false,
            sticker: sticker.clone(),
            after: Some(id()),
            epoch: None,
        },
        ChatPayload::SelfText {
            peer_key: key(),
            peer_username: name(),
            msg_id: id(),
            body: FALLBACK.into(),
            ts: 1_800_000_000,
            reply: reply.clone(),
            expire_secs,
            fwd: false,
            sticker: sticker.clone(),
            after: Some(id()),
        },
        ChatPayload::ForwardIncoming {
            from_key: key(),
            from_username: name(),
            msg_id: id(),
            body: FALLBACK.into(),
            ts: 1_800_000_000,
            reply,
            attachment: None,
            expire_secs,
            sticker,
        },
    ]
}

fn body_of(p: &ChatPayloadV0173) -> &str {
    match p {
        ChatPayloadV0173::Text { body, .. }
        | ChatPayloadV0173::GroupText { body, .. }
        | ChatPayloadV0173::SelfText { body, .. }
        | ChatPayloadV0173::ForwardIncoming { body, .. } => body,
    }
}

#[test]
fn a_v0_1_73_client_shows_the_words() {
    for payload in payloads(Some(picture(500))) {
        let sent = serde_json::to_vec(&payload).unwrap();
        let read: ChatPayloadV0173 = serde_json::from_slice(&sent).expect("an old client reads it");
        assert_eq!(body_of(&read), "🖼️ Sticker (update Sona to see it)");
    }
}

#[test]
fn a_message_without_one_is_v0_1_73s_very_bytes() {
    for payload in payloads(None) {
        let sent = serde_json::to_string(&payload).unwrap();
        let old: ChatPayloadV0173 = serde_json::from_str(&sent).unwrap();
        assert_eq!(serde_json::to_string(&old).unwrap(), sent);
        // …and what such a client sends reads here as a message without one.
        let read: ChatPayload = serde_json::from_str(&sent).unwrap();
        assert_eq!(sticker_of(read), None);
    }
}

fn sticker_of(p: ChatPayload) -> Option<Sticker> {
    match p {
        ChatPayload::Text { sticker, .. }
        | ChatPayload::GroupText { sticker, .. }
        | ChatPayload::SelfText { sticker, .. }
        | ChatPayload::ForwardIncoming { sticker, .. } => sticker,
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_is_no_sticker_leaves_the_message_its_words() {
    let with = |field: &str| {
        let json =
            format!(r#"{{"t":"text","body":"words","ts":1,"from":"bob","sticker":{field}}}"#);
        let ChatPayload::Text { body, sticker, .. } =
            serde_json::from_str(&json).unwrap_or_else(|e| panic!("{field}: {e}"))
        else {
            unreachable!()
        };
        assert_eq!(body, "words");
        sticker
    };
    assert_eq!(
        with(r#"{"v":1,"w":2,"h":3,"webp":"aGk="}"#),
        Some(Sticker {
            w: 2,
            h: 3,
            webp: b"hi".to_vec()
        })
    );
    // A field of a later version beside the ones known here does no harm.
    assert!(with(r#"{"v":1,"w":2,"h":3,"webp":"aGk=","pack":"x"}"#).is_some());
    let long = "A".repeat((MAX_BYTES / 3 + 1) * 4);
    for bad in [
        "null".to_string(),
        "7".into(),
        "[]".into(),
        "{}".into(),
        r#"{"v":2,"w":2,"h":3,"webp":"aGk="}"#.into(),
        r#"{"v":1,"w":0,"h":3,"webp":"aGk="}"#.into(),
        r#"{"v":1,"w":513,"h":3,"webp":"aGk="}"#.into(),
        r#"{"v":1,"w":-1,"h":3,"webp":"aGk="}"#.into(),
        r#"{"v":1,"w":2,"h":3,"webp":""}"#.into(),
        r#"{"v":1,"w":2,"h":3,"webp":"!!"}"#.into(),
        r#"{"v":1,"w":2,"h":3,"webp":17}"#.into(),
        format!(r#"{{"v":1,"w":2,"h":3,"webp":"{long}"}}"#),
    ] {
        assert_eq!(with(&bad), None, "{:.60}", bad);
    }
}

/// Two accounts, and a session from the first to the second.
fn two() -> (Account, Account) {
    let account = || crypto_core::create_account("Correct-Horse-1!").unwrap().0;
    let (mut a, mut b) = (account(), account());
    let bundle = b.ratchet().create_bundle();
    a.ratchet().establish_outbound(&bundle).unwrap();
    (a, b)
}

/// What the relay takes in one request (`http::MAX_BODY_BYTES` there).
const RELAY_BODY: usize = 64 * 1024;

#[test]
fn the_largest_sticker_fits_a_request_in_every_payload() {
    let (mut a, mut b) = two();
    let to = b.ratchet_ref().identity_key();
    let mailbox = "ab".repeat(32);
    let mut requests = Vec::new();
    for payload in payloads(Some(picture(MAX_BYTES))) {
        // The first of a session is the longest: it carries the keys that open it.
        let env = seal_payload_to(&mut a, &mailbox, &to, &payload, &"f".repeat(32)).unwrap();
        let request = serde_json::to_vec(&env).unwrap().len();
        assert!(request <= RELAY_BODY, "{request} bytes: {payload:?}");
        requests.push(request);
        let frame = serde_json::json!({ "type": "message", "envelope": env }).to_string();
        let Decoded::Event { mut event, .. } = decode_frame(&frame, &mut b) else {
            panic!("does not open: {payload:?}")
        };
        assert_eq!(
            event.sticker_mut().unwrap().take(),
            Some(picture(MAX_BYTES))
        );
    }
    // All of a size to whoever watches, and nothing larger would fit: the next size of the
    // padding does not.
    assert!(requests.iter().max().unwrap() - requests.iter().min().unwrap() < 100);
    assert!(requests[0] * 5 / 4 > RELAY_BODY);
    // One made here is two sizes of the padding smaller.
    for payload in payloads(Some(picture(MADE_BYTES))) {
        let env = seal_payload_to(&mut a, &mailbox, &to, &payload, &"f".repeat(32)).unwrap();
        let request = serde_json::to_vec(&env).unwrap().len();
        assert!(request <= 40_500, "{request} bytes: {payload:?}");
    }
}

#[test]
fn a_sticker_never_prints_its_picture() {
    let event = InboundEvent::Message {
        sender_identity_key: "k".into(),
        sender_username: "bob".into(),
        msg_id: "m".into(),
        body: FALLBACK.into(),
        sent_at: 1,
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: Some(picture(300)),
    };
    let printed = format!("{event:?}");
    assert!(printed.contains("Sticker(512x384)"), "{printed}");
    assert!(printed.len() < 400, "{printed}");
}
