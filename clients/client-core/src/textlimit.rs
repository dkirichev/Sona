//! How long a message can be.
//!
//! The relay takes a request of 64 KiB, and a message is one request for each device it goes
//! to. In it the text is inside a JSON payload, padded to its bucket (`padding`), and base64
//! twice over: the largest bucket that gets in holds 34 KiB. What is in the payload besides the
//! text — names, ids, a quoted message — has [`MAX_TEXT`]'s distance from that.
//!
//! Nothing longer is sealed, whatever it is ([`padded`]): its key would be spent on something
//! the relay refuses. A profile picture has the same measure, and room to spare in it
//! ([`MAX_PICTURE`]): a group's also goes along with the list of its members to whoever joins.

use crate::{padding, ChatPayload, ClientError};

/// The most a text may take, in bytes as it is written in the payload.
pub const MAX_TEXT: usize = 32 * 1024;

/// The longest request the relay takes (`MAX_BODY_BYTES` there).
pub(crate) const RELAY_TAKES: usize = 64 * 1024;
/// The largest bucket that fits into one, sealed.
const LARGEST_BUCKET: usize = 34_641;

/// The most a profile or group picture may take to be sent, as the `data:` address it is. (One
/// that comes in may take more: [`crate::history::MAX_AVATAR_BYTES`].)
pub const MAX_PICTURE: usize = 24_000;

/// `payload` as it is sealed: written and padded, if one message carries it. A group's picture
/// that does not fit in with a long list of members is left out of it.
pub(crate) fn padded(payload: &ChatPayload) -> Result<Vec<u8>, ClientError> {
    let written = |payload: &ChatPayload| {
        let json = serde_json::to_vec(payload).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let padded = padding::pad(&json);
        match padded.len() > LARGEST_BUCKET {
            true => Err(ClientError::TooLong),
            false => Ok(padded),
        }
    };
    match (written(payload), payload) {
        (
            Err(ClientError::TooLong),
            ChatPayload::GroupRoster {
                epoch,
                name,
                disappearing_secs,
                avatar: Some(_),
                beside,
            },
        ) => written(&ChatPayload::GroupRoster {
            epoch: epoch.clone(),
            name: name.clone(),
            disappearing_secs: *disappearing_secs,
            avatar: None,
            beside: beside.clone().map(crate::history::Beside::without_picture),
        }),
        (written, _) => written,
    }
}

/// Is `picture` one that can be sent? If not, why, in words for the user.
pub fn check_picture(picture: &str) -> Result<(), &'static str> {
    if !crate::history::valid_avatar(picture) {
        return Err("this picture cannot be used");
    }
    match picture.len() > MAX_PICTURE {
        true => Err("this picture is too large to send — choose another one"),
        false => Ok(()),
    }
}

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

    /// What is posted for `payload`, sealed over a session just opened (its messages carry the
    /// opening, and are the longest).
    fn posted(payload: &ChatPayload) -> Result<usize, ClientError> {
        let (mut alice, _) =
            crypto_core::create_account_with_username("alice", "Alice-Password-1!").unwrap();
        let mut bob = crypto_core::ratchet::RatchetEngine::new();
        let key = bob.identity_key();
        alice
            .ratchet()
            .establish_outbound(&bob.create_bundle())
            .unwrap();
        let id = "f".repeat(32);
        let env = seal_payload_to(&mut alice, &"ab".repeat(32), &key, payload, &id)?;
        Ok(serde_json::to_vec(&env).unwrap().len())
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
        let size = posted(&copy("x".repeat(MAX_TEXT))).unwrap();
        assert!(size <= RELAY_TAKES);
        // It is not far from the most there is: another bucket would not get in, and nothing in
        // it is sealed.
        assert!(size * 5 / 4 > RELAY_TAKES);
        let longer = posted(&copy("x".repeat(MAX_TEXT + 2048)));
        assert!(matches!(longer, Err(ClientError::TooLong)));
    }

    /// A picture with the longest text under it, in answer to a message.
    #[test]
    fn a_picture_with_the_longest_text_can_answer_a_message() {
        let id = "f".repeat(64);
        let ChatPayload::SelfText { reply, .. } = copy(String::new()) else {
            unreachable!()
        };
        let attachment = crate::AttachmentRef {
            blob_id: id.clone(),
            key: "k".repeat(44),
            filename: "\u{444}".repeat(127),
            size: 10 * 1024 * 1024,
            content_hash: "h".repeat(44),
            ts: u64::MAX,
            voice: false,
            duration_secs: 0,
            caption: Some("x".repeat(MAX_TEXT)),
            peaks: Vec::new(),
            px: Some((30_000, 30_000)),
            reply,
        };
        let payload = ChatPayload::GroupFile {
            group_id: id.clone(),
            attachment,
            ts: u64::MAX,
            expire_secs: Some(u64::MAX),
            fwd: true,
            after: Some(id),
            epoch: Some(u64::MAX),
        };
        assert!(posted(&payload).unwrap() <= RELAY_TAKES);
    }

    fn picture(len: usize) -> String {
        let head = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
        format!("{head}{}", "A".repeat(len - head.len()))
    }

    /// The largest picture there can be goes with everything that carries one; one that is larger
    /// is refused with words before anything is sealed.
    #[test]
    fn a_picture_gets_in_or_is_refused_with_words() {
        let largest = picture(MAX_PICTURE);
        assert_eq!(check_picture(&largest), Ok(()));
        let larger = picture(MAX_PICTURE + 1);
        assert!(check_picture(&larger).unwrap_err().contains("too large"));
        let not_one = "https://example.org/a.png";
        assert!(check_picture(not_one).unwrap_err().contains("cannot"));
        let avatar = Some(largest);
        for payload in [
            ChatPayload::Profile {
                avatar: avatar.clone(),
            },
            ChatPayload::SelfProfile {
                avatar: avatar.clone(),
                set: Some((u64::MAX, "f".repeat(64))),
            },
            ChatPayload::GroupAvatar {
                group_id: "f".repeat(64),
                avatar,
                at: Some(1 << 52),
            },
        ] {
            assert!(posted(&payload).unwrap() <= RELAY_TAKES);
        }
    }

    /// A member is let in, or taken out, whatever the picture: with a list too long for both, or a
    /// picture from before there was a limit, the list goes without.
    #[test]
    fn a_groups_list_of_members_goes_with_its_picture_or_without() {
        let roster = |members: usize, avatar: usize| {
            let member = |i: usize| kt_log::GroupMemberEntry {
                username: format!("member-{i:03}"),
                identity_key: "k".repeat(43),
            };
            ChatPayload::GroupRoster {
                epoch: kt_log::GroupEpoch {
                    group_id: "f".repeat(64),
                    seq: 1,
                    members: (0..members).map(member).collect(),
                    admin_key: "a".repeat(43),
                    admin_identity_key: "k".repeat(43),
                    prev_admin_key: Some("a".repeat(43)),
                    timestamp: u64::MAX,
                    signature: "s".repeat(86),
                },
                name: "A group".into(),
                disappearing_secs: Some(0),
                avatar: Some(picture(avatar)),
                beside: Some(crate::history::Beside {
                    since: (0..members as u64).map(|n| 1_000_000 + n).collect(),
                    ..Default::default()
                }),
            }
        };
        let goes_with = |payload: &ChatPayload| {
            assert!(posted(payload).unwrap() <= RELAY_TAKES);
            let json = padding::unpad(&padded(payload).unwrap()).unwrap();
            match serde_json::from_slice(&json).unwrap() {
                ChatPayload::GroupRoster { epoch, avatar, .. } => {
                    (epoch.members.len(), avatar.is_some())
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(goes_with(&roster(80, MAX_PICTURE)), (80, true));
        let most = kt_log::MAX_GROUP_MEMBERS;
        assert_eq!(goes_with(&roster(most, MAX_PICTURE)), (most, false));
        assert_eq!(goes_with(&roster(3, 200_000)), (3, false));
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
