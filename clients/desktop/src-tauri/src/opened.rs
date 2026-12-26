//! What a message frame that did not open says to the user, if anything.

use std::time::Duration;

use crate::*;

/// How long the page is not told of a message that did not open (see [`say_unless_it_comes`]).
pub(crate) const SAY_UNOPENED_AFTER: Duration = Duration::from_secs(30);

/// Messages came that did not open: the page is to say so, unless each of them has come again by
/// then and opened.
///
/// Whoever wrote one may have sealed it a second time while the first post of it hung in a network
/// that was gone. Once that is back the two get here in any order, the first perhaps too late for
/// the keys this device has kept. Nothing is lost then, and nobody is to be told to reset a
/// session.
pub(crate) async fn say_unless_it_comes(
    inner: &Arc<Mutex<Session>>,
    ids: Vec<String>,
    after: Duration,
) {
    tokio::time::sleep(after).await;
    let s = inner.lock().await;
    // (Locked meanwhile: nobody can say; the page of a locked vault shows none of it.)
    if s.account.is_some() && !ids.iter().all(|id| s.history.has_opened(id)) {
        eng().emit("undecryptable", ());
    }
}

/// A message frame was dropped unopened or unread (`Decoded::Ignore`). Notes what it was,
/// and says whether the user should be warned that a session may be desynced.
///
/// Never silently: a desynced ratchet makes every message from that peer vanish while both
/// ends still report "connected", and only the sender can heal it (`Client::
/// reset_sessions_with`). But only a message that failed to *open* can mean that. A repeat
/// of one opened here is not one (`History::has_opened`); nor is one that opened into a kind
/// this version does not read (a newer peer's), nor a frame that is not a message at all.
/// The line carries no content, no key and no full id: the envelope's kind and wake class,
/// whether it opens a session, why it was dropped, whose device it names (a pre-key
/// message names its sender in the clear; a ratchet message names nobody), and an id tag
/// to match the sender's own lines.
pub(crate) fn warn_of_dropped(
    history: &client_core::History,
    id: Option<&str>,
    dropped: Option<&client_core::Dropped>,
) -> bool {
    let Some(id) = id else { return false };
    if history.has_opened(id) {
        crate::diag!("[delivery] a repeat of a message already opened: dropped");
        return false;
    }
    let Some(d) = dropped else { return false };
    let kind = d.kind.map_or("?".to_string(), |k| format!("{k:?}"));
    let wake = d.wake.map_or("?".to_string(), |w| format!("{w:?}"));
    let opens = match d.prekey {
        Some(true) => "session-opening",
        Some(false) => "ratchet",
        None => "unparsed",
    };
    let from = match d.sender_key.as_deref() {
        None => "names no sender",
        Some(k) if history.self_primary_key() == Some(k) || history.is_own_device(k) => {
            "from one of this account's devices"
        }
        Some(k) if history.device_owner(k).is_some() => "from a device of a known account",
        Some(_) => "from a device in no roster held here",
    };
    // The id is the sender's to choose: cut on a character boundary, never mid-character
    // (a panic here would kill the delivery loop before the ack, on every reconnect).
    let tag = id.char_indices().nth(8).map_or(id, |(at, _)| &id[..at]);
    let what = format!("{kind} {opens} message, wake {wake}, {from}, id {tag}…");
    if d.failed_to_open() {
        crate::diag!(
            "client: inbound message could not be decrypted ({:?}: {what}) — dropping it. \
             A contact's secure session is likely desynced; reset it from that chat's settings.",
            d.why
        );
        true
    } else {
        crate::diag!("[delivery] a message dropped unread ({:?}: {what})", d.why);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dropped(why: client_core::DropReason) -> client_core::Dropped {
        client_core::Dropped {
            kind: None,
            wake: None,
            prekey: Some(false),
            why,
            sender_key: None,
        }
    }

    /// The id is the sender's: one cut mid-character must not panic (it would kill the
    /// delivery loop before the frame is acked, on every reconnect).
    #[test]
    fn a_dropped_message_with_any_id_is_noted() {
        let history = client_core::History::new();
        let lost = dropped(client_core::DropReason::NoSession);
        for id in ["€€€€€€", "ab", "0123456789abcdef", ""] {
            assert!(warn_of_dropped(&history, Some(id), Some(&lost)));
        }
        let unread = dropped(client_core::DropReason::UnknownPayload);
        assert!(!warn_of_dropped(&history, Some("x€y"), Some(&unread)));
    }

    /// What did not open is said, unless the same message comes once more and does.
    #[tokio::test]
    async fn one_that_comes_again_and_opens_is_not_said_to_be_lost() {
        let account = crate::call::group_test_mesh::account("alice");
        let inner = Arc::new(Mutex::new(Session {
            account: Some(account),
            ..Session::default()
        }));
        let soon = Duration::from_millis(20);
        let late = || vec!["late".to_string()];
        let said = || {
            let all = crate::engine::observed::take();
            let of_it = |e: &&String| e.starts_with("emit undecryptable");
            all.iter().filter(of_it).count()
        };
        said();
        say_unless_it_comes(&inner, late(), soon).await;
        assert_eq!(said(), 1);
        inner.lock().await.history.note_opened("late");
        say_unless_it_comes(&inner, late(), soon).await;
        assert_eq!(said(), 0);
        let one_lost = vec!["late".to_string(), "lost".to_string()];
        say_unless_it_comes(&inner, one_lost, soon).await;
        assert_eq!(said(), 1);
    }

    /// A second copy of a message that was opened is no sign of a broken session — nor when it
    /// comes after a restart, to a history read from the disk.
    #[test]
    fn a_repeat_is_not_warned_about() {
        let mut history = client_core::History::new();
        let lost = dropped(client_core::DropReason::NoSession);
        assert!(warn_of_dropped(&history, Some("again"), Some(&lost)));
        history.note_opened("again");
        assert!(!warn_of_dropped(&history, Some("again"), Some(&lost)));
        let restarted = client_core::History::open(&[1; 32], &history.seal(&[1; 32]));
        assert!(!warn_of_dropped(&restarted, Some("again"), Some(&lost)));
    }
}
