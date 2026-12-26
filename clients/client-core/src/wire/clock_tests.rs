//! Call deadlines on the wire are in relay time; nothing else is moved.

use super::*;
use crate::callstate::CallTerminalReason;

fn id(byte: u8) -> String {
    format!("{byte:02x}").repeat(16)
}

/// One of every payload that carries a call deadline, all stamped at `t`.
fn call_payloads(t: u64) -> Vec<ChatPayload> {
    let reason = CallTerminalReason::CallerCancelled;
    vec![
        ChatPayload::CallOfferV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            call_id: id(3),
            key_b64: "k".into(),
            created_at: t,
            ring_expires_at: t + 45,
            expires_at: t + 60,
            from: "alice".into(),
            caller_device_id: "0".into(),
            reply_to_mailbox: "a".repeat(64),
            caps: Vec::new(),
            resume_of: String::new(),
        },
        ChatPayload::CallAnswerClaimV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            claim_nonce: id(4),
            answering_device_id: "0".into(),
            reply_to_mailbox: "a".repeat(64),
            caps: Vec::new(),
            expires_at: t + 60,
        },
        ChatPayload::CallWinnerV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            claim_nonce: id(4),
            winner_device_id: "0".into(),
            expires_at: t + 60,
        },
        ChatPayload::CallBusyV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            device_id: "0".into(),
            expires_at: t + 60,
        },
        ChatPayload::CallTerminalV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            reason,
            from: "alice".into(),
            actor_device_id: "0".into(),
            expires_at: t + 60,
        },
        ChatPayload::GroupCallOfferV2 {
            group_id: "g".into(),
            call_instance_id: id(1),
            ring_id: id(5),
            offer_id: id(2),
            call_id: id(3),
            key_b64: "k".into(),
            created_at: t,
            ring_expires_at: t + 45,
            expires_at: t + 60,
            from: "alice".into(),
            caller_device_id: "0".into(),
            coordinator_username: "alice".into(),
            coordinator_identity_key: "key".into(),
            coordinator_device_id: "0".into(),
            coordinator_reply_to_mailbox: "a".repeat(64),
            resume: false,
            caps: crate::groupshare::caps_for(true),
        },
        ChatPayload::GroupCallAnswerClaimV2 {
            group_id: "g".into(),
            call_instance_id: id(1),
            ring_id: id(5),
            claim_nonce: id(4),
            answering_device_id: "0".into(),
            reply_to_mailbox: "a".repeat(64),
            expires_at: t + 60,
        },
        ChatPayload::GroupCallWinnerV2 {
            group_id: "g".into(),
            call_instance_id: id(1),
            ring_id: id(5),
            claim_nonce: id(4),
            winner_device_id: "0".into(),
            expires_at: t + 60,
        },
        ChatPayload::GroupCallTerminalV2 {
            group_id: "g".into(),
            call_instance_id: id(1),
            ring_id: id(5),
            reason,
            actor_device_id: "0".into(),
            coordinator_username: "alice".into(),
            coordinator_identity_key: "key".into(),
            coordinator_device_id: "0".into(),
            expires_at: t + 60,
            moved_to: String::new(),
        },
        ChatPayload::SelfCallTerminalV2 {
            call_instance_id: id(1),
            offer_id: id(2),
            reason,
            actor_device_id: "0".into(),
            expires_at: t + 60,
        },
    ]
}

/// Every call signal the relay may expire is one whose deadlines get converted, and
/// the other way round. The relay's expiry is read off the payload *after* the
/// conversion, so a variant missing from either list would be a signal the relay
/// judges on the sender's clock again — the fault this exists to remove.
#[test]
fn every_call_signal_is_converted_and_nothing_else_is() {
    const T: u64 = 1_800_000_000;
    for payload in call_payloads(T) {
        assert_eq!(
            envelope_expiry_for(&payload),
            Some(T + 60),
            "a call signal names its own relay expiry: {payload:?}"
        );
        // A device 25 s behind the relay.
        let sealed = payload
            .in_relay_time(25)
            .expect("a call signal is converted");
        assert_eq!(
            envelope_expiry_for(&sealed),
            Some(T + 85),
            "the relay is given a deadline on its own clock: {payload:?}"
        );
        // …and a device 25 s behind reading it back gets its own deadlines again.
        let mut opened = sealed.clone();
        assert!(opened.rebase_call_times(-25));
        assert_eq!(
            serde_json::to_value(&opened).unwrap(),
            serde_json::to_value(&payload).unwrap(),
            "there and back is the identity"
        );
        // A device whose clock agrees with the relay puts the same bytes on the wire
        // it always did: nothing is even cloned.
        assert!(payload.in_relay_time(0).is_none());
    }
}

/// Whole offers move together, so the ring window and the signal lifetime a sender
/// chose are exactly what the receiver sees — only *when* they sit changes.
#[test]
fn an_offers_windows_survive_the_conversion() {
    const T: u64 = 1_800_000_000;
    for delta in [-7_200, -31, 31, 7_200] {
        let mut offer = call_payloads(T).remove(0);
        offer.rebase_call_times(delta);
        let ChatPayload::CallOfferV2 {
            created_at,
            ring_expires_at,
            expires_at,
            ..
        } = offer
        else {
            unreachable!()
        };
        assert_eq!(created_at as i64, T as i64 + delta);
        assert_eq!(ring_expires_at - created_at, 45);
        assert_eq!(expires_at - created_at, 60);
    }
}

/// Message timestamps are what the user reads in the transcript, and timers are
/// durations. Neither is a call deadline and neither may move.
#[test]
fn messages_keep_their_own_timestamps() {
    const T: u64 = 1_800_000_000;
    let mut text = ChatPayload::Text {
        body: "hi".into(),
        ts: T,
        from: "alice".into(),
        reply: None,
        expire_secs: Some(3_600),
        fwd: false,
        sticker: None,
    };
    assert!(text.in_relay_time(90).is_none());
    assert!(!text.rebase_call_times(90));
    let ChatPayload::Text {
        ts, expire_secs, ..
    } = text
    else {
        unreachable!()
    };
    assert_eq!(ts, T);
    assert_eq!(expire_secs, Some(3_600));

    let mut timer = ChatPayload::Timer {
        secs: Some(60),
        at: Some(1),
        from: String::new(),
    };
    assert!(!timer.rebase_call_times(90));
    assert!(timer.in_relay_time(90).is_none());
}
