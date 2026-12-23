//! How long a message can be.
//!
//! The relay takes a request of 64 KiB, and a message is one request for each device it goes
//! to. In it the text is inside a JSON payload, padded to its bucket (`padding`), and base64
//! twice over: the largest bucket that gets in holds 34 KiB. What is in the payload besides the
//! text — names, ids, a quoted message — has [`MAX_TEXT`]'s distance from that.

/// The most a text may take, in bytes as it is written in the payload.
pub const MAX_TEXT: usize = 32 * 1024;

/// A text that does not fit into one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "This text is too long for one message: it has {chars} characters, and the first {fit} of \
     them fit. Shorten it, or send it in parts."
)]
pub struct TooLong {
    pub chars: usize,
    /// How many of its characters, from the first, one message holds.
    pub fit: usize,
}

/// What `c` takes in a JSON string.
fn written(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

/// Does `text` fit into one message?
pub fn check_text(text: &str) -> Result<(), TooLong> {
    let mut bytes = 0;
    for (fit, c) in text.chars().enumerate() {
        bytes += written(c);
        if bytes > MAX_TEXT {
            let chars = text.chars().count();
            return Err(TooLong { chars, fit });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{seal_payload_to, ChatPayload, ReplyRef};

    /// The relay's `MAX_BODY_BYTES`.
    const RELAY_TAKES: usize = 64 * 1024;

    /// What is posted for `payload`, sealed over a session just opened (its messages carry the
    /// opening, and are the longest).
    fn posted(payload: &ChatPayload) -> usize {
        let (mut alice, _) =
            crypto_core::create_account_with_username("alice", "Alice-Password-1!").unwrap();
        let mut bob = crypto_core::ratchet::RatchetEngine::new();
        let key = bob.identity_key();
        alice
            .ratchet()
            .establish_outbound(&bob.create_bundle())
            .unwrap();
        let id = "f".repeat(32);
        let env = seal_payload_to(&mut alice, &"ab".repeat(32), &key, payload, &id).unwrap();
        serde_json::to_vec(&env).unwrap().len()
    }

    fn copy(body: String) -> ChatPayload {
        let id = "f".repeat(64);
        ChatPayload::SelfText {
            peer_key: "k".repeat(44),
            peer_username: "\u{1F600}".repeat(32),
            msg_id: id.clone(),
            body,
            ts: u64::MAX,
            reply: Some(ReplyRef {
                msg_id: id.clone(),
                preview: "\u{1}".repeat(81),
            }),
            expire_secs: Some(u64::MAX),
            fwd: true,
            after: Some(id),
            sticker: None,
        }
    }

    #[test]
    fn the_longest_text_gets_in_with_everything_a_message_can_carry() {
        assert!(posted(&copy("x".repeat(MAX_TEXT))) <= RELAY_TAKES);
        // It is not far from the most there is: another bucket does not get in.
        assert!(posted(&copy("x".repeat(MAX_TEXT + 2048))) > RELAY_TAKES);
    }

    #[test]
    fn what_a_text_takes_is_counted_as_it_is_written() {
        for text in [
            "x",
            "\"\\\n\r\t\u{8}\u{c}",
            "\u{1}\u{1f}\u{7f}",
            "жé€😀\u{2028}",
        ] {
            let written: usize = text.chars().map(written).sum();
            assert_eq!(written, serde_json::to_string(text).unwrap().len() - 2);
        }
        assert_eq!(check_text(&"x".repeat(MAX_TEXT)), Ok(()));
        let cyrillic = "ж".repeat(20_000);
        assert_eq!(
            check_text(&cyrillic),
            Err(TooLong {
                chars: 20_000,
                fit: MAX_TEXT / 2
            })
        );
        let why = check_text(&cyrillic).unwrap_err().to_string();
        assert!(why.contains("20000") && why.contains("16384"), "{why}");
    }
}
