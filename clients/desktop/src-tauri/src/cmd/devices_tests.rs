//! A new device put on the account's list (`cmd::devices`), on the primary, against a stand-in
//! relay that takes the lists or turns them down.

use std::time::Duration;

use super::devices::{approve, audit_list};
use crate::call::test_relay::{Asked, Net};
use crate::cmd::unlock_steps_tests::locked;
use crate::*;

const PASSWORD: &str = "Alice-Password-123!";

/// Alice's primary, unlocked, and a request made on a new device of hers.
async fn primary_and_request() -> (Arc<Mutex<Session>>, LinkRequest, Asked) {
    let (inner, _, asked) = locked("alice");
    let made = create_account_with_username_bound("alice", PASSWORD, device_key().as_ref());
    let (account, vault) = made.unwrap();
    {
        let mut s = inner.lock().await;
        std::fs::write(s.vault_path(), vault).unwrap();
        let key = account.ratchet_ref().identity_key();
        s.history.set_self_primary_key(&key);
        s.account = Some(account);
    }
    let (new, _, _) = locked("alice");
    new.lock().await.client = Some(asked.client());
    let code = super::linking::start(&new, "alice", PASSWORD)
        .await
        .unwrap();
    (inner, serde_json::from_str(&code).unwrap(), asked)
}

fn listed(s: &Session) -> Vec<String> {
    let pin = s.history.pinned_roster("alice");
    let devices = pin.map(|p| p.devices.clone()).unwrap_or_default();
    devices.into_iter().map(|d| d.device_id).collect()
}

#[tokio::test]
async fn an_approval_that_another_list_got_ahead_of_is_made_once_more() {
    let (inner, req, asked) = primary_and_request().await;
    asked.answer_lists(&[409, 409]);
    assert!(approve(&inner, &req, "Another-Password-1!").await.is_err());
    assert_eq!(asked.lists().len(), 0, "a wrong password lists nothing");
    approve(&inner, &req, PASSWORD).await.unwrap();
    assert_eq!(asked.lists().len(), 3);
    assert!(asked.lists()[2].contains(&req.device_id));
    let s = inner.lock().await;
    assert_eq!(listed(&s), ["0", &req.device_id]);
    assert!(s.history.handover_due().is_some());
}

#[tokio::test]
async fn an_approval_that_did_not_get_out_leaves_everything_as_it_was() {
    let (inner, req, asked) = primary_and_request().await;
    asked.answer_lists(&[500]);
    assert!(approve(&inner, &req, PASSWORD).await.is_err());
    {
        let s = inner.lock().await;
        assert!(listed(&s).is_empty());
        assert!(s.history.handover_due().is_none());
    }
    approve(&inner, &req, PASSWORD).await.unwrap();
    assert_eq!(listed(&*inner.lock().await), ["0", &req.device_id]);
}

#[tokio::test]
async fn nobody_waits_for_an_approval_the_relay_does_not_answer() {
    let (inner, req, asked) = primary_and_request().await;
    asked.set_net(Net::BlackHole);
    let under_way = {
        let inner = inner.clone();
        tokio::spawn(async move { approve(&inner, &req, PASSWORD).await })
    };
    // (Checking the password takes a moment of its own.)
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _ = inner.lock().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    for _ in 0..20 {
        let free = tokio::time::timeout(Duration::from_millis(200), inner.lock()).await;
        drop(free.expect("held while the relay is asked"));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!under_way.is_finished());
    under_way.abort();
}

/// The look at our own list that is taken when the settings open.
#[tokio::test]
async fn nobody_waits_for_the_look_at_our_own_devices() {
    let (inner, _, asked) = primary_and_request().await;
    asked.set_net(Net::BlackHole);
    let look = {
        let inner = inner.clone();
        tokio::spawn(async move { audit_list(&inner).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..20 {
        let free = tokio::time::timeout(Duration::from_millis(200), inner.lock()).await;
        drop(free.expect("held while the relay is asked"));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!look.is_finished());
    look.abort();
}
