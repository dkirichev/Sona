//! "My code": what an account shows for somebody beside it to scan, and what scanning one does.
//!
//! The code holds a username and the account's public identity key. It proves nothing by
//! itself: a contact is added and marked as verified only if key transparency has that same
//! key for that name. The code says which key the person in front of us means, the log says
//! which key the relay gives everybody, and only the two together are worth the shield.

use crate::*;
use client_core::{ContactCheck, ContactOutcome};

/// What the page puts into the QR.
#[derive(Serialize)]
pub struct MyCodeView {
    pub(crate) username: String,
    /// The account's identity key: on a linked device its primary's, which is the one that is
    /// published for the name.
    pub(crate) key: String,
}

#[derive(Serialize)]
pub struct ScannedView {
    /// `verified` | `key_changed` (it is their key, and not the one we knew: the user accepts
    /// it first) | `differs` (the log has another key for that name: nothing was added).
    pub(crate) status: &'static str,
    pub(crate) username: String,
    pub(crate) peer: String,
}

#[tauri::command]
pub async fn my_code(state: tauri::State<'_, AppState>) -> Result<MyCodeView, String> {
    my_code_of(&*state.inner.lock().await)
}

fn my_code_of(s: &Session) -> Result<MyCodeView, String> {
    let account = s.account.as_ref().ok_or("locked")?;
    if s.history.revoked() {
        return Err("this device was unlinked from its account".into());
    }
    let key = if s.history.is_primary_device() {
        account.ratchet_ref().identity_key()
    } else {
        s.history
            .self_primary_key()
            .ok_or("this device does not know its account's key yet: try again in a moment")?
            .to_string()
    };
    Ok(MyCodeView {
        username: account.account_id().to_string(),
        key,
    })
}

/// Add the person whose code was scanned, and mark them as verified.
#[tauri::command]
pub async fn add_by_code(
    state: tauri::State<'_, AppState>,
    username: String,
    key: String,
) -> Result<ScannedView, String> {
    add_by_code_inner(&state.inner, username.trim(), key.trim()).await
}

/// The log's answer to "is `key` the one published for this name?" ([`Client::check_contact`],
/// asked as if `key` were the one we knew).
///
/// [`Client::check_contact`]: client_core::Client::check_contact
fn is_the_published_one(check: &ContactCheck, key: &str) -> bool {
    matches!(check, ContactCheck::Done(ContactOutcome::Unchanged(c)) if c.identity_key == key)
}

pub(crate) async fn add_by_code_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    key: &str,
) -> Result<ScannedView, String> {
    if username.is_empty() || key.is_empty() {
        return Err("this code is not complete".into());
    }
    let seen = |status, peer: &str| ScannedView {
        status,
        username: username.to_string(),
        peer: peer.to_string(),
    };
    let (snap, my_key) = {
        let s = inner.lock().await;
        let account = s.account.as_ref().ok_or("locked")?;
        let mine = my_code_of(&s)?;
        if mine.key == key || account.account_id() == username {
            return Err("that's your own code".into());
        }
        (
            crate::cmd::off_lock::Snapshot::take(&s)?,
            account.ratchet_ref().identity_key(),
        )
    };
    // Before anything is kept: the scanned key against the log.
    let check = snap
        .client
        .check_contact(&my_key, username, Some(key), true)
        .await
        .map_err(|e| e.to_string())?;
    if !is_the_published_one(&check, key) {
        return Ok(seen("differs", ""));
    }
    let_in(inner, key).await?;
    let chat = crate::cmd::chat::open_chat_inner(inner, username.to_string()).await?;
    if chat.peer != key {
        return Ok(seen("differs", "")); // (published anew between the two looks)
    }
    if chat.status == "key_changed" {
        return Ok(seen("key_changed", key));
    }
    if !chat.verified {
        let mut s = inner.lock().await;
        // Whatever happened meanwhile: only the contact that was just looked at.
        if s.history.pinned_contact_key(username) != Some(key) {
            return Err("this contact changed while it was being checked: scan again".into());
        }
        s.history.pin_contact(username, key, true);
        s.history
            .record_system(key, &format!("You verified {username}"), now_secs());
        s.persist()?;
    }
    Ok(seen("verified", key))
}

/// Somebody whose request waits here is let in by scanning their code. (Before they are
/// filed under their name: a request does not move to a name that is there already, and what
/// they send would go on waiting.)
async fn let_in(inner: &Arc<Mutex<Session>>, key: &str) -> Result<(), String> {
    let waits = inner.lock().await.history.is_request_pending(key);
    if waits {
        crate::cmd::requests::accept_inner(inner, key).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::unlock_steps_tests::locked;
    use client_core::Contact;

    fn contact(key: &str) -> Contact {
        Contact {
            username: "theo".into(),
            identity_hash: String::new(),
            identity_key: key.into(),
            safety_number: String::new(),
        }
    }

    #[test]
    fn only_the_published_key_counts() {
        let same = ContactCheck::Done(ContactOutcome::Unchanged(contact("theo-key")));
        assert!(is_the_published_one(&same, "theo-key"));
        assert!(!is_the_published_one(&same, "other-key"));
        let other = ContactCheck::Done(ContactOutcome::KeyChanged {
            username: "theo".into(),
            previous_identity_key: "theo-key".into(),
            new_identity_key: "other-key".into(),
            new_safety_number: String::new(),
        });
        assert!(!is_the_published_one(&other, "theo-key"));
        assert!(!is_the_published_one(&other, "other-key"));
    }

    /// A relay whose answer proves nothing: nobody is added, nobody is verified, whatever the
    /// code says. A contact who was there stays as they were.
    #[tokio::test]
    async fn a_code_the_log_does_not_back_adds_nobody() {
        let _device = crate::test_device::take().await;
        let (inner, account, _asked) = locked("maya");
        {
            let mut s = inner.lock().await;
            s.account = Some(account);
            s.history.pin_contact("carol", "carol-key", false);
        }
        assert!(add_by_code_inner(&inner, "theo", "theo-key").await.is_err());
        assert!(add_by_code_inner(&inner, "carol", "carol-key")
            .await
            .is_err());
        let s = inner.lock().await;
        assert_eq!(s.history.pinned_contact_key("theo"), None);
        assert!(!s.history.contact_verified("carol"));
    }

    /// The code of a linked device names the account's key, not the device's own.
    #[tokio::test]
    async fn every_device_of_an_account_shows_the_same_code() {
        let _device = crate::test_device::take().await;
        let (inner, account, _asked) = locked("maya");
        let mut s = inner.lock().await;
        assert!(my_code_of(&s).is_err(), "nothing while locked");
        let own = account.ratchet_ref().identity_key();
        s.account = Some(account);
        assert_eq!(my_code_of(&s).unwrap().key, own);
        s.history.set_self_device(&"c0".repeat(16), false);
        s.history.set_self_primary_key("the-primary");
        let code = my_code_of(&s).unwrap();
        assert_eq!(
            (code.username.as_str(), code.key.as_str()),
            ("maya", "the-primary")
        );
        drop(s);
        // …and none of its devices adds the account itself.
        for (name, key) in [("maya", "x"), ("anyone", "the-primary")] {
            let refused = add_by_code_inner(&inner, name, key).await;
            assert_eq!(refused.err().as_deref(), Some("that's your own code"));
        }
    }

    /// They scanned us first and wrote: their request waits when we scan them.
    #[tokio::test]
    async fn scanning_somebody_accepts_their_request() {
        let _device = crate::test_device::take().await;
        let (inner, account, _asked) = locked("maya");
        {
            let mut s = inner.lock().await;
            s.account = Some(account);
            s.history.apply(&InboundEvent::Message {
                sender_identity_key: "theo-key".into(),
                sender_username: "theo".into(),
                msg_id: "m1".into(),
                body: "it's me".into(),
                sent_at: now_secs(),
                reply: None,
                expire_secs: None,
                forwarded: false,
                sticker: None,
            });
            assert!(s.history.request_pending_for_key("theo-key"));
        }
        let_in(&inner, "theo-key").await.unwrap();
        let_in(&inner, "nobody").await.unwrap();
        let s = inner.lock().await;
        assert!(!s.history.request_pending_for_key("theo-key"));
        assert_eq!(s.history.pinned_contact_key("theo"), Some("theo-key"));
    }
}
