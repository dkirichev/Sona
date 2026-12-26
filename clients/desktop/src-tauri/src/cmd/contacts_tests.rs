//! Our picture goes to everybody we share a session with, from the disk: what a device of theirs
//! gets was saved before, and a restart sends the rest.

use std::sync::atomic::Ordering;

use super::super::group_circle::{circle, quiet};
use super::super::queue::queue_tests::{on_disk, until};
use super::*;

const PICTURE: &str = "data:image/png;base64,iVBORw0KGgo=";

/// Bob's phone and Carol's get it, sealed copies saved before the first is posted; and nobody gets
/// it a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn our_picture_is_saved_before_it_is_sent_and_sent_once() {
    let c = circle().await;
    let inner = &c.t.inner;
    c.t.asked.hold_posts();
    let picture = Some(PICTURE.to_string());
    set_my_avatar_inner(inner, picture.clone()).await.unwrap();
    until("posting", async || {
        c.t.asked.holding.load(Ordering::SeqCst) >= 2
    })
    .await;
    let disk = on_disk(inner).await;
    for (who, n) in [("bob", 0), ("carol", 0)] {
        assert!(disk.outbox_holds(&c.device((who, n)).mailbox), "{who}");
        assert!(!disk.profile_send_needed(who), "{who}: it goes by itself");
    }
    c.t.asked.let_posts_in();
    quiet(inner).await;
    // The same again is nothing new.
    spawn_profile_reconcile(inner.clone(), "bob".into());
    set_my_avatar_inner(inner, picture.clone()).await.unwrap();
    quiet(inner).await;
    for who in ["bob", "carol"] {
        let got = c.has((who, 0)).events;
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            matches!(&got[0], InboundEvent::ProfileUpdate { avatar, .. } if *avatar == picture)
        );
    }
}

/// Bob is blocked while our picture still waits for him: it does not go, and goes when he is not
/// blocked any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picture_a_block_took_back_goes_when_it_ends() {
    let c = circle().await;
    let (inner, asked) = (&c.t.inner, &c.t.asked);
    let bobs = c.device(("bob", 0)).mailbox.clone();
    asked.answer_to(Some((&bobs, 429)));
    let picture = Some(PICTURE.to_string());
    set_my_avatar_inner(inner, picture.clone()).await.unwrap();
    until("it waits for him", async || {
        inner.lock().await.history.outbox_holds(&bobs) && asked.refused.load(Ordering::SeqCst) > 0
    })
    .await;
    set_blocked_inner(inner, "bob", true).await.unwrap();
    asked.answer_to(None);
    quiet(inner).await;
    assert!(c.has(("bob", 0)).events.is_empty());
    set_blocked_inner(inner, "bob", false).await.unwrap();
    until("he has it", async || c.has(("bob", 0)).events.len() == 1).await;
    let got = c.has(("bob", 0)).events;
    assert!(matches!(&got[0], InboundEvent::ProfileUpdate { avatar, .. } if *avatar == picture));
}

/// A long list of contacts gets a large picture a few at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_picture_goes_to_a_few_contacts_at_a_time() {
    let c = circle().await;
    let inner = &c.t.inner;
    let n = 40;
    {
        let mut s = inner.lock().await;
        for i in 0..n {
            let mut theirs = crypto_core::ratchet::RatchetEngine::new();
            let bundle = theirs.create_bundle();
            let alice = s.account.as_mut().unwrap();
            alice.ratchet().establish_outbound(&bundle).unwrap();
            let name = format!("contact{i}");
            s.history.pin_contact(&name, &theirs.identity_key(), false);
        }
    }
    let picture = format!(
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB{}",
        "A".repeat(20_000)
    );
    let most = std::sync::atomic::AtomicUsize::new(0);
    let watch = async {
        loop {
            let load = inner.lock().await.history.outbox_load();
            most.fetch_max(load, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    };
    let all = async {
        set_my_avatar_inner(inner, Some(picture)).await.unwrap();
        // (Those, the three there were, and that it is set, for our own other device: which ones we
        // have is asked of the relay.)
        c.with(until("everybody has it", async || {
            c.t.asked.arrived.load(Ordering::SeqCst) == n + 4
        }))
        .await;
    };
    tokio::select! {
        () = watch => unreachable!(),
        () = all => {}
    }
    let most = most.load(Ordering::SeqCst);
    assert!((1..PICTURES_AT_ONCE + 10).contains(&most), "{most}");
}

/// A chat stays open while its contact takes another name: what is written there from then on
/// goes to the name they have now, and there is one contact.
#[test]
fn an_open_chat_learns_the_name_its_contact_goes_by_now() {
    use super::super::chat::goes_by;
    let mut h = History::new();
    h.pin_contact("bob", "bobs-key", false);
    assert_eq!(goes_by(&h, "bobs-key", "bob"), None);
    assert_eq!(goes_by(&h, "a-stranger", "bob"), None);
    assert!(h.rename_contact("bobs-key", "bobby"));
    assert_eq!(goes_by(&h, "bobs-key", "bob").as_deref(), Some("bobby"));
    assert_eq!(goes_by(&h, "bobs-key", "bobby"), None);
    // The old name is another person's by now.
    h.pin_contact("bob", "anothers-key", false);
    assert_eq!(goes_by(&h, "bobs-key", "bob").as_deref(), Some("bobby"));
    assert_eq!(goes_by(&h, "anothers-key", "bob"), None);
}
