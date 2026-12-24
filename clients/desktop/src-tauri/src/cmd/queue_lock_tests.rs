//! The vault locks while something waits: what is sealed goes all the same, while it is locked,
//! in the order it was sealed; and the unlock finds it out.

use super::super::queue_tests::{ids, locked, rows, send, shown, unlock, until_asked};
use super::*;

/// A sticker is held back for its size, a text waits behind it, and the vault locks. Both go
/// when the sticker's turn comes, the vault still locked, to every device in their order. A
/// device that joined the contact's account meanwhile gets them at the unlock, and nobody
/// anything twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_behind_a_sticker_that_is_held_back_goes_while_the_vault_is_locked() {
    let t = linked();
    let sticker = have(&t.inner, 1).await;
    // Bigger than `have`'s: one that is held back.
    let large = {
        let s = t.inner.lock().await;
        let webp = vec![7u8; client_core::sticker::MADE_BYTES];
        let mut large = sticker.clone();
        large.webp = webp;
        s.keep_sticker(&large.webp).unwrap();
        s.add_my_sticker(large.reference()).unwrap();
        large.reference().hash
    };
    let primary = device(client_core::PRIMARY_DEVICE_ID, &t.bob_key);
    let (tablet, tablets) = super::super::queue_devices_tests::bobs_new_device(&t).await;
    t.keep_routes();
    bobs_devices(&t, 1, vec![primary.clone()]);
    crate::large_posts::nothing_left_for(&t.client, Duration::from_secs(4));
    send_sticker_inner(&t.inner, "bob", None, &large, None)
        .await
        .unwrap();
    let text = send(&t.inner, "bob", "after it").await.msg_id;
    // Two copies each: for Bob, and for our own other device.
    until("sealed", async || {
        t.inner.lock().await.history.outbox_len() == 4
    })
    .await;
    // Long enough ago that nobody may post them any more without a look at Bob's devices.
    t.inner.lock().await.history.age_unsent_for_tests(15);
    let account = locked(&t.inner).await;
    assert!(t.asked.posted.lock().unwrap().is_empty(), "held back");
    let bobs = identity_hash_for("bob");
    until("gone while locked", async || {
        t.asked.posted.lock().unwrap().len() == 4
    })
    .await;
    assert!(t.inner.lock().await.account.is_none());
    let to_bob = to(&t.asked, &bobs);
    assert_eq!((to_bob.len(), &to_bob[1]), (2, &text));
    // Our own device's copies have ids of their own; the larger one is the sticker.
    let ours: Vec<usize> = {
        let posted = t.asked.posted.lock().unwrap();
        let ours = posted.iter().filter(|e| e["to"] == *t.linked_mailbox);
        ours.map(|e| e["ciphertext"].as_str().unwrap().len())
            .collect()
    };
    assert!(ours.len() == 2 && ours[0] > ours[1], "{ours:?}");

    t.keep_our_route();
    bobs_devices(&t, 2, vec![primary, tablet]);
    unlock(&t.inner, account).await;
    out(&t.inner, &to_bob[0]).await;
    out(&t.inner, &text).await;
    assert_eq!(to(&t.asked, &tablets), to_bob);
    assert_eq!(to(&t.asked, &bobs), to_bob, "once");
    assert_eq!(to(&t.asked, &t.linked_mailbox).len(), 2, "once");
    let peer = t.bob_key.clone();
    assert_eq!(
        shown(&t.inner, &peer).await,
        rows(&[("Sticker", "sent"), ("after it", "sent")])
    );
}

/// The network fails under a post as the vault locks, and is back a moment later: it goes, and
/// what is behind it, without waiting for the unlock.
#[tokio::test]
async fn a_post_that_is_lost_at_a_lock_is_made_again_while_it_is_locked() {
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.set_net(Net::Down);
    let one = send(&owner.inner, pair.peer_name, "one").await;
    let two = send(&owner.inner, pair.peer_name, "two").await;
    until("sealed", async || {
        owner.inner.lock().await.history.outbox_len() == 2
    })
    .await;
    let account = locked(&owner.inner).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    owner.asked.set_net(Net::Up);
    let arrived = |a: &crate::call::group_test_mesh::Asked| {
        a.arrived.load(std::sync::atomic::Ordering::SeqCst)
    };
    until_asked("both", &owner.asked, arrived, 2).await;
    assert!(owner.inner.lock().await.account.is_none());
    unlock(&owner.inner, account).await;
    out(&owner.inner, &two.msg_id).await;
    assert_eq!(ids(&owner.take_posted()), [one.msg_id, two.msg_id]);
}

/// The same when the post was already out as the vault locked, and ends without an answer after
/// it.
#[tokio::test]
async fn a_post_that_was_out_at_a_lock_and_is_lost_is_made_again_while_it_is_locked() {
    let count = |n: &std::sync::atomic::AtomicUsize| n.load(std::sync::atomic::Ordering::SeqCst);
    let pair = pair().await;
    let owner = &pair.owner;
    owner.asked.hold_posts();
    owner.asked.drop_posts(1);
    let one = send(&owner.inner, pair.peer_name, "one").await;
    until_asked("on its way", &owner.asked, |a| count(&a.holding), 1).await;
    let two = send(&owner.inner, pair.peer_name, "two").await;
    until("sealed", async || {
        owner.inner.lock().await.history.outbox_len() == 2
    })
    .await;
    let account = locked(&owner.inner).await;
    owner.asked.let_posts_in();
    until_asked("both", &owner.asked, |a| count(&a.arrived), 2).await;
    assert!(owner.inner.lock().await.account.is_none());
    unlock(&owner.inner, account).await;
    out(&owner.inner, &two.msg_id).await;
    assert_eq!(ids(&owner.take_posted()), [one.msg_id, two.msg_id]);
}
