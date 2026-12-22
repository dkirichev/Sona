//! How often a message puts the vault and the history on the disk. Both are written whole each
//! time, with the session locked: once per device it goes to is a third of a second of a long
//! history's owner waiting, for every message to a group.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use client_core::history::RosterDevice;

use super::queue_devices_tests::{bobs_devices, bobs_new_device, to};
use super::queue_tests::{on_disk, out, send, until, until_asked};
use super::*;
use crate::cmd::own_order_tests::{device, linked, Linked};
use crate::privfile::counted::writes_in;

/// Alice (with a linked device) and Bob, who has the devices returned, `n` of them.
async fn bob_on(n: usize) -> (Linked, Vec<RosterDevice>) {
    let t = linked();
    t.inner.lock().await.prefs.relay_multi_device = Some(true);
    let mut devices = vec![device(client_core::PRIMARY_DEVICE_ID, &t.bob_key)];
    while devices.len() < n {
        devices.push(bobs_new_device(&t).await.0);
    }
    t.inner.lock().await.persist().unwrap();
    (t, devices)
}

/// `doing`, with Bob on `devices` as the log would give him, however long it takes.
async fn known<T>(
    t: &Linked,
    seq: u64,
    devices: &[RosterDevice],
    doing: impl Future<Output = T>,
) -> T {
    let keep = async {
        loop {
            t.keep_our_route();
            bobs_devices(t, seq, devices.to_vec());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        biased;
        () = keep => unreachable!(),
        done = doing => done,
    }
}

/// Writes for one message to Bob's `n` devices and our linked one, from pressing "send" until
/// the last copy is in and off the disk's outbox.
async fn writes_for_one(t: &Linked, n: usize, group: bool) -> usize {
    let dir = t.inner.lock().await.data_dir.clone();
    let posted = || t.asked.posted.lock().unwrap().len();
    let before = (writes_in(&dir), posted());
    let m = if group {
        let convo = t.group_id.clone();
        cmd::groups::send_group_inner(&t.inner, convo, "hi".into(), None)
            .await
            .unwrap()
    } else {
        send(&t.inner, "bob", "hi").await
    };
    out(&t.inner, &m.msg_id).await;
    until("everything in, and off the disk's outbox", async || {
        t.inner.lock().await.history.outbox_is_empty() && on_disk(&t.inner).await.outbox_is_empty()
    })
    .await;
    assert_eq!(posted() - before.1, n + 1);
    writes_in(&dir) - before.0
}

/// Recorded, sealed, the recipient's copies in, our own copy in: four, however many devices —
/// and one more for every two seconds a slow relay takes. (Bob takes devices off his account
/// here as he pleases: nine, three, one.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_written_a_few_times_however_many_devices_it_goes_to() {
    let (t, devices) = bob_on(9).await;
    let mut counts = Vec::new();
    for (seq, (n, group)) in (1..).zip([(9, false), (9, true), (3, false), (3, true), (1, false)]) {
        let writes = known(&t, seq, &devices[..n], writes_for_one(&t, n, group)).await;
        counts.push((n, group, writes));
    }
    println!("(devices, to a group, writes): {counts:?}");
    assert!(counts.iter().all(|c| c.2 <= 7), "{counts:?}");
}

/// One of the posts takes its time: what the others got in does not stay in the disk's outbox
/// until it is through.
#[tokio::test]
async fn what_is_in_is_off_the_disk_soon_though_another_post_hangs() {
    let (t, devices) = bob_on(2).await;
    known(&t, 1, &devices, one_hangs(&t, &devices[1].device_id)).await;
}

async fn one_hangs(t: &Linked, tablet: &str) {
    let mailbox = t.client.device_mailbox("bob", tablet).unwrap();
    // The tablet's is refused for rate, again and again.
    t.asked.answer_to(Some((&mailbox, 429)));
    let m = send(&t.inner, "bob", "hi").await;
    let refused = |a: &crate::call::group_test_mesh::Asked| a.refused.load(Ordering::SeqCst);
    until_asked("refused", &t.asked, refused, 1).await;
    until("in", async || {
        to(&t.asked, &identity_hash_for("bob")).len() == 1
    })
    .await;
    let mut disk = History::new();
    until("off the disk's outbox", async || {
        disk = on_disk(&t.inner).await;
        !disk.outbox_holds(&identity_hash_for("bob"))
    })
    .await;
    assert!(disk.outbox_holds(&mailbox));
    // For its own sake: not with the write that a look at the devices makes, ten seconds on.
    let sealed = disk.unsent_by_id(&m.msg_id).and_then(|m| m.sealed.clone());
    let sealed = sealed.expect("still waiting");
    assert_eq!(sealed.checked_at, sealed.at, "written late");
    assert!(t.inner.lock().await.history.outbox_holds(&mailbox));
    t.asked.answer_to(None);
    out(&t.inner, &m.msg_id).await;
}
