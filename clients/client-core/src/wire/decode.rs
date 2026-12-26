//! Server-frame decoding: one WS frame in, one [`Decoded`] out. Split from the
//! payload definitions in `wire/mod.rs` so neither side grows back into a monolith.

use super::{ChatPayload, DropReason, Dropped};
use crate::*;

/// What a decoded server WS frame means to the client.
// `InboundEvent` is intentionally a wide enum. A `Decoded` lives for one turn of the delivery
// loop: not worth a `Box` (and its derefs at every shell match site).
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Decoded {
    /// The server has flushed the queued backlog; frames after this are real-time.
    Ready,
    /// The server rejected our signed challenge — reconnect with a fresh nonce.
    AuthFailed,
    /// This device's mailbox no longer exists: revoked from the roster (or account
    /// deleted). Terminal — unlink locally, do not reconnect.
    Revoked,
    /// A decrypted inbound event. Apply it, then [`Subscription::ack`] `ack_msg_id`.
    Event {
        event: InboundEvent,
        ack_msg_id: String,
    },
    /// Nothing to deliver. When `ack_msg_id` is `Some`, the frame was a message this
    /// account can **never** decrypt (corrupt, replayed after the ratchet advanced, or
    /// not for us) — ack it anyway, or it sits in the mailbox forever, is redelivered on
    /// every reconnect, and eventually fills the mailbox cap so *new* messages bounce.
    /// `dropped` says what such a message frame was, as far as that can be told unopened.
    Ignore {
        ack_msg_id: Option<String>,
        dropped: Option<Dropped>,
    },
}

pub(crate) fn ack_frame(msg_id: &str) -> String {
    json!({ "type": "ack", "msg_id": msg_id }).to_string()
}

/// Parse one server frame: an inbound message becomes a decrypted [`InboundEvent`] to
/// deliver + ack. Undecryptable/malformed message frames come back as
/// [`Decoded::Ignore`] *with their msg_id* so the caller can purge them (see enum docs).
pub fn decode_frame(text: &str, account: &mut Account) -> Decoded {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Decoded::Ignore {
            ack_msg_id: None,
            dropped: None,
        };
    };
    match v["type"].as_str() {
        Some("ready") => Decoded::Ready,
        Some("auth_failed") => Decoded::AuthFailed,
        Some("revoked") => Decoded::Revoked,
        Some("message") => {
            // Salvage the msg_id even off frames we end up unable to decode, so they can
            // still be acked out of the mailbox.
            let raw_id = v["envelope"]["msg_id"].as_str().map(str::to_string);
            let mut dropped = Dropped {
                kind: None,
                wake: None,
                prekey: None,
                why: DropReason::Malformed,
                sender_key: None,
            };
            let ignore = |id: Option<String>, dropped: Dropped| Decoded::Ignore {
                ack_msg_id: id,
                dropped: Some(dropped),
            };
            let Ok(envelope) = serde_json::from_value::<Envelope>(v["envelope"].clone()) else {
                return ignore(raw_id, dropped);
            };
            dropped.kind = Some(envelope.kind);
            dropped.wake = Some(envelope.wake);
            let Ok(cipher) = serde_json::from_str::<CiphertextMessage>(&envelope.ciphertext) else {
                return ignore(raw_id, dropped);
            };
            dropped.prekey = Some(cipher.message_type == 0);
            let (sender, wire) = match account.ratchet().decrypt_unattributed(&cipher) {
                Ok(opened) => opened,
                // Not for us / corrupt / already consumed.
                Err(e) => {
                    dropped.why = match e {
                        crypto_core::ratchet::RatchetError::Malformed(_) => DropReason::Malformed,
                        crypto_core::ratchet::RatchetError::NoSession => DropReason::NoSession,
                        _ => DropReason::NotOpened,
                    };
                    dropped.sender_key = crypto_core::ratchet::prekey_sender(&cipher);
                    return ignore(raw_id, dropped);
                }
            };
            let parsed = STANDARD_NO_PAD
                .decode(&wire)
                .ok()
                .and_then(|padded| padding::unpad(&padded))
                .and_then(|json| serde_json::from_slice::<ChatPayload>(&json).ok())
                .map(|mut payload| {
                    // Call deadlines arrive in the relay's time; everything downstream
                    // compares them against the local clock, so bring them back to it
                    // here — the one place every inbound signal passes (see `relayclock`).
                    payload.rebase_call_times(-crate::relayclock::offset_secs());
                    payload
                });
            let Some(payload) = parsed else {
                dropped.why = DropReason::UnknownPayload;
                dropped.sender_key = Some(sender);
                return ignore(Some(envelope.msg_id), dropped);
            };
            let event = payload.into_event(sender, &envelope.msg_id);
            Decoded::Event {
                event,
                ack_msg_id: envelope.msg_id,
            }
        }
        _ => Decoded::Ignore {
            ack_msg_id: None,
            dropped: None,
        },
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    // A reaction body serializes internally-tagged ("t") and round-trips.
    #[test]
    fn reaction_payload_round_trips() {
        let p = ChatPayload::Reaction {
            target_msg_id: "abc".into(),
            emoji: "🔥".into(),
            add: true,
            ts: 42,
        };
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"t\":\"reaction\""));
        match serde_json::from_str::<ChatPayload>(&json).unwrap() {
            ChatPayload::Reaction {
                target_msg_id,
                emoji,
                add,
                ..
            } => {
                assert_eq!(target_msg_id, "abc");
                assert_eq!(emoji, "🔥");
                assert!(add);
            }
            _ => panic!("wrong variant"),
        }
    }

    // An old client decoding a NEW variant it doesn't know must fail-soft (parse error),
    // which the delivery loop turns into an acked-away Ignore — never a poisoned mailbox.
    #[test]
    fn unknown_variant_degrades_gracefully() {
        let future = r#"{"t":"some_future_variant","x":1}"#;
        let parsed: Option<ChatPayload> = serde_json::from_str(future).ok();
        assert!(parsed.is_none());
    }

    // Typing is ephemeral wire-only; it still round-trips as a body.
    #[test]
    fn typing_payload_round_trips() {
        let json = serde_json::to_string(&ChatPayload::Typing { typing: true }).unwrap();
        assert!(matches!(
            serde_json::from_str::<ChatPayload>(&json).unwrap(),
            ChatPayload::Typing { typing: true }
        ));
    }

    // Every v2 call signal is explicitly short-lived and requests either a ring wake or
    // an urgent silent control wake.
    #[test]
    fn wake_classes_per_payload() {
        let text = ChatPayload::Text {
            body: "hi".into(),
            ts: 1,
            from: "a".into(),
            reply: None,
            expire_secs: None,
            fwd: false,
            sticker: None,
        };
        assert_eq!(wake_class_for(&text), WakeClass::Normal);
        let offer = |resume_of: &str| ChatPayload::CallOfferV2 {
            call_instance_id: "1".repeat(32),
            offer_id: "2".repeat(32),
            call_id: "c".into(),
            key_b64: "k".into(),
            created_at: 1,
            ring_expires_at: 46,
            expires_at: 61,
            from: "a".into(),
            caller_device_id: "0".into(),
            reply_to_mailbox: "a".repeat(64),
            caps: vec![],
            resume_of: resume_of.into(),
        };
        assert_eq!(wake_class_for(&offer("")), WakeClass::Call);
        assert_eq!(
            wake_class_for(&offer("old-media-call")),
            WakeClass::CallControl
        );
        assert_eq!(envelope_expiry_for(&offer("")), Some(61));
        let mut group_offer = ChatPayload::GroupCallOfferV2 {
            group_id: "g".into(),
            call_instance_id: "1".repeat(32),
            ring_id: "4".repeat(32),
            offer_id: "2".repeat(32),
            call_id: "c".into(),
            key_b64: "k".into(),
            created_at: 1,
            ring_expires_at: 46,
            expires_at: 61,
            from: "a".into(),
            caller_device_id: "0".into(),
            coordinator_username: "a".into(),
            coordinator_identity_key: "key".into(),
            coordinator_device_id: "0".into(),
            coordinator_reply_to_mailbox: "b".repeat(64),
            resume: false,
            caps: Vec::new(),
        };
        assert_eq!(wake_class_for(&group_offer), WakeClass::Call);
        if let ChatPayload::GroupCallOfferV2 { resume, .. } = &mut group_offer {
            *resume = true;
        }
        assert_eq!(wake_class_for(&group_offer), WakeClass::CallControl);
        for silent in [
            ChatPayload::Typing { typing: true },
            ChatPayload::Receipt {
                ids: vec!["m".into()],
                seen: true,
            },
            ChatPayload::SelfSeen {
                peer_key: "p".into(),
                ids: vec!["m".into()],
            },
        ] {
            assert_eq!(wake_class_for(&silent), WakeClass::None);
        }
        for control in [
            ChatPayload::CallAnswerClaimV2 {
                call_instance_id: "1".repeat(32),
                offer_id: "2".repeat(32),
                claim_nonce: "3".repeat(32),
                answering_device_id: "0".into(),
                reply_to_mailbox: "a".repeat(64),
                caps: vec![],
                expires_at: 61,
            },
            ChatPayload::CallWinnerV2 {
                call_instance_id: "1".repeat(32),
                offer_id: "2".repeat(32),
                claim_nonce: "3".repeat(32),
                winner_device_id: "0".into(),
                expires_at: 61,
            },
            ChatPayload::CallBusyV2 {
                call_instance_id: "1".repeat(32),
                offer_id: "2".repeat(32),
                device_id: "0".into(),
                expires_at: 61,
            },
            ChatPayload::CallTerminalV2 {
                call_instance_id: "1".repeat(32),
                offer_id: "2".repeat(32),
                reason: callstate::CallTerminalReason::CallerCancelled,
                from: "alice".into(),
                actor_device_id: "0".into(),
                expires_at: 61,
            },
            ChatPayload::GroupCallTerminalV2 {
                group_id: "g".into(),
                call_instance_id: "1".repeat(32),
                ring_id: "4".repeat(32),
                reason: callstate::CallTerminalReason::DeclinedHere,
                actor_device_id: "0".into(),
                coordinator_username: "a".into(),
                coordinator_identity_key: "key".into(),
                coordinator_device_id: "0".into(),
                expires_at: 61,
                moved_to: String::new(),
            },
            ChatPayload::GroupCallAnswerClaimV2 {
                group_id: "g".into(),
                call_instance_id: "1".repeat(32),
                ring_id: "4".repeat(32),
                claim_nonce: "3".repeat(32),
                answering_device_id: "0".into(),
                reply_to_mailbox: "a".repeat(64),
                expires_at: 61,
            },
            ChatPayload::GroupCallWinnerV2 {
                group_id: "g".into(),
                call_instance_id: "1".repeat(32),
                ring_id: "4".repeat(32),
                claim_nonce: "3".repeat(32),
                winner_device_id: "0".into(),
                expires_at: 61,
            },
            ChatPayload::SelfCallTerminalV2 {
                call_instance_id: "1".repeat(32),
                offer_id: "2".repeat(32),
                reason: callstate::CallTerminalReason::AnsweredElsewhere,
                actor_device_id: "0".into(),
                expires_at: 61,
            },
        ] {
            assert_eq!(wake_class_for(&control), WakeClass::CallControl);
            assert_eq!(envelope_expiry_for(&control), Some(61));
        }
    }

    #[test]
    fn v1_call_payloads_are_rejected() {
        for old in [
            r#"{"t":"call_offer","call_id":"c","key_b64":"k","ts":1}"#,
            r#"{"t":"call_answer","call_id":"c","accept":true}"#,
            r#"{"t":"call_end","call_id":"c"}"#,
            r#"{"t":"group_call_offer","group_id":"g","call_id":"c","key_b64":"k"}"#,
            r#"{"t":"group_call_end","group_id":"g","call_instance":"c"}"#,
            r#"{"t":"self_call_handled","call_id":"c"}"#,
        ] {
            assert!(serde_json::from_str::<ChatPayload>(old).is_err());
        }
    }

    // A caption + waveform peaks survive a round trip, and an OLD attachment JSON (without
    // either field) still decodes — backward compatible optional fields.
    #[test]
    fn attachment_caption_and_peaks_backward_compatible() {
        let a = AttachmentRef {
            blob_id: "b".into(),
            key: "k".into(),
            filename: "pic.png".into(),
            size: 10,
            content_hash: "h".into(),
            ts: 1,
            voice: false,
            duration_secs: 0,
            caption: Some("look at this".into()),
            peaks: vec![1, 2, 3],
            px: Some((1200, 800)),
            reply: None,
        };
        let json = serde_json::to_string(&a).unwrap();
        let back: AttachmentRef = serde_json::from_str(&json).unwrap();
        assert_eq!(back.caption.as_deref(), Some("look at this"));
        assert_eq!(back, a);

        // A client from before `px` reads the same message, without it.
        #[derive(serde::Deserialize)]
        struct V0175 {
            blob_id: String,
            caption: Option<String>,
            peaks: Vec<u8>,
        }
        let theirs: V0175 = serde_json::from_str(&json).unwrap();
        assert_eq!((theirs.blob_id.as_str(), theirs.peaks.len()), ("b", 3));
        assert_eq!(theirs.caption, back.caption);
        // What is no picture says nothing of it: byte for byte what it was.
        let file = AttachmentRef { px: None, ..a };
        assert!(!serde_json::to_string(&file).unwrap().contains("px"));

        // Legacy attachment: no caption/peaks keys at all.
        let legacy =
            r#"{"blob_id":"b","key":"k","filename":"f","size":1,"content_hash":"h","ts":1}"#;
        let old: AttachmentRef = serde_json::from_str(legacy).unwrap();
        assert_eq!(old.caption, None);
        assert!(old.peaks.is_empty());
        assert_eq!(old.picture_size(), None);

        // What a sender says of it is not taken at its word.
        for (px, taken) in [
            ((3000, 2000), true),
            ((0, 10), false),
            ((10, 0), false),
            ((u32::MAX, 1), false),
        ] {
            let said = AttachmentRef {
                px: Some(px),
                ..old.clone()
            };
            assert_eq!(said.picture_size().is_some(), taken, "{px:?}");
        }
    }
}
