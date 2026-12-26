//! The phone's own lock, opened for an answer: it counts for that answer and nothing else.

use super::keyguard::{before_the_prompt, said, Next, Outcome};
use crate::call::group_test_mesh::account;
use crate::*;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

/// Presses are counted up across the process, as `CallActivity` does it.
fn press() -> i64 {
    static PRESSES: AtomicI64 = AtomicI64::new(1);
    PRESSES.fetch_add(1, Ordering::SeqCst)
}

/// A phone at its lock screen with its vault open, and a call ringing on it.
async fn ringing() -> (Arc<Mutex<Session>>, String, String) {
    notifier::keyguard::set(true);
    let inner: Arc<Mutex<Session>> = Arc::default();
    let (call, ring) = {
        let mut s = inner.lock().await;
        s.account = Some(account("alice"));
        s.prefs.require_unlock_to_answer = true;
        ring_in(&mut s)
    };
    (inner, call, ring)
}

fn ring_in(s: &mut Session) -> (String, String) {
    let id = client_core::callstate::random_call_id;
    let offer = PendingOffer {
        call_instance_id: id(),
        offer_id: id(),
        ring_handle: id(),
        call_id: "room".into(),
        key_b64: String::new(),
        username: "bob".into(),
        peer_key: "bob-key".into(),
        caller_device_id: "0".into(),
        caller_reply_to_mailbox: "b".repeat(64),
        expires_at: now_secs() + 60,
        caps: Vec::new(),
    };
    let ids = (offer.call_instance_id.clone(), offer.ring_handle.clone());
    s.incoming = Some(offer);
    ids
}

/// Answer pressed on the ring's own window, in front of the lock screen.
async fn pressed(inner: &Arc<Mutex<Session>>, ring: &str) -> i64 {
    let press = press();
    said(press, Outcome::Asked);
    let answer = serde_json::json!({ "action": "answer_call", "call_id": ring, "press": press });
    notif_action(inner, &answer.to_string()).await;
    press
}

async fn next(inner: &Arc<Mutex<Session>>, call: &str) -> Next {
    before_the_prompt(inner, call, now_secs() + 30).await
}

/// Is the answer still held, and was the ring not taken up?
async fn held(inner: &Arc<Mutex<Session>>) -> bool {
    let went = resume_pending_unlock(inner).await;
    let s = inner.lock().await;
    !went && s.pending_unlock.is_some() && s.incoming.is_some()
}

/// Nothing of the test waits on the engine once it let go of the device.
async fn over(inner: &Arc<Mutex<Session>>) {
    inner.lock().await.pending_unlock = None;
    notifier::keyguard::set(false);
}

#[tokio::test]
async fn a_pin_typed_for_the_answer_is_not_asked_for_again() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    let press = pressed(&inner, &ring).await;
    // Nobody is prompted while the lock screen is asking.
    let asking = tokio::time::timeout(Duration::from_millis(1200), next(&inner, &call)).await;
    assert!(asking.is_err(), "{asking:?}");
    assert!(held(&inner).await);

    said(press, Outcome::Proved);
    assert_eq!(next(&inner, &call).await, Next::Vouched);
    resume_pending_unlock(&inner).await;
    let s = inner.lock().await;
    assert!(
        s.pending_unlock.is_none() && s.incoming.is_none(),
        "taken up"
    );
    // Changes to the account go by this one: a call answered is no leave for them.
    assert!(s.last_presence_ok.is_none());
    drop(s);
    over(&inner).await;
}

#[tokio::test]
async fn a_lock_screen_that_asked_nobody_proves_nobody() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    let press = pressed(&inner, &ring).await;
    said(press, Outcome::NothingAsked);
    assert_eq!(next(&inner, &call).await, Next::Prompt);
    assert!(held(&inner).await);
    // The check of before is what lets it go.
    inner.lock().await.last_presence_ok = Some(std::time::Instant::now());
    resume_pending_unlock(&inner).await;
    assert!(inner.lock().await.incoming.is_none());
    over(&inner).await;
}

/// Backed out of the PIN: nothing is answered, and nobody is prompted in front of a phone that is
/// still locked. Unlocked by hand while the answer still waits, it asks as before.
#[tokio::test]
async fn a_lock_screen_that_stays_answers_nothing() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    let press = pressed(&inner, &ring).await;
    said(press, Outcome::Stays);
    // (What a press came to stays that.)
    said(press, Outcome::Proved);
    let waits = tokio::time::timeout(Duration::from_millis(1200), next(&inner, &call)).await;
    assert!(waits.is_err(), "{waits:?}");
    assert!(held(&inner).await);
    notifier::keyguard::set(false);
    assert_eq!(next(&inner, &call).await, Next::Prompt);
    assert!(held(&inner).await);
    over(&inner).await;
}

/// The window that was to say what became of the lock screen went without a word.
#[tokio::test]
async fn a_lock_screen_that_is_gone_unheard_is_asked_about_as_before() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    pressed(&inner, &ring).await;
    notifier::keyguard::set(false);
    assert_eq!(next(&inner, &call).await, Next::Prompt);
    assert!(held(&inner).await);
    over(&inner).await;
}

#[tokio::test]
async fn an_unlock_counts_for_its_own_call_only() {
    let _device = crate::test_device::take().await;
    let (inner, first, ring) = ringing().await;
    let old = pressed(&inner, &ring).await;
    // Another call is answered before the word about the first comes.
    let (second, ring) = ring_in(&mut *inner.lock().await);
    let new = pressed(&inner, &ring).await;
    said(old, Outcome::Proved);
    assert_eq!(next(&inner, &first).await, Next::Over);
    assert!(held(&inner).await, "not by the unlock of the other");
    said(new, Outcome::Proved);
    assert_eq!(next(&inner, &second).await, Next::Vouched);

    // Marked, it is over; the next answer starts without it, wherever it is given.
    let (third, ring) = ring_in(&mut *inner.lock().await);
    call::system::answered(&inner, &ring).await;
    assert_eq!(next(&inner, &third).await, Next::Prompt);
    assert!(held(&inner).await);
    over(&inner).await;
}

/// The window that is started for an answer given on a headset may never come up.
#[tokio::test]
async fn a_window_that_never_asks_is_not_waited_for() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    call::system::answered(&inner, &ring).await;
    let press = press();
    inner.lock().await.pending_unlock.as_mut().unwrap().press = press;
    let early = tokio::time::timeout(Duration::from_secs(1), next(&inner, &call)).await;
    assert!(early.is_err(), "it has a moment to ask: {early:?}");
    let asked = tokio::time::timeout(Duration::from_secs(8), next(&inner, &call)).await;
    assert_eq!(asked, Ok(Next::Prompt));
    assert!(held(&inner).await);
    over(&inner).await;
}

/// The phone's lock is not the vault's.
#[tokio::test]
async fn a_locked_vault_still_has_to_be_opened() {
    let _device = crate::test_device::take().await;
    let (inner, call, ring) = ringing().await;
    let press = pressed(&inner, &ring).await;
    let vault = inner.lock().await.account.take();
    said(press, Outcome::Proved);
    assert_eq!(next(&inner, &call).await, Next::Vouched);
    assert!(held(&inner).await);
    // Opened, it goes on by itself.
    inner.lock().await.account = vault;
    resume_pending_unlock(&inner).await;
    assert!(inner.lock().await.incoming.is_none());
    over(&inner).await;
}
