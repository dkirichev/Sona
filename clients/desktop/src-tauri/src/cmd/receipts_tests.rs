//! An open group says it was read each time it is drawn.

use super::*;
use crate::call::group_test_mesh::{account, group};
use crate::privfile::counted::writes_in;

/// What is new in it is written once, and what is not is not: the whole history goes into every
/// write, and in a busy group it is drawn several times a second.
#[tokio::test]
async fn a_group_without_anything_new_is_not_written_for() {
    let g = group(30);
    let mut s = Session {
        account: Some(account("alice")),
        data_dir: std::env::temp_dir().join(format!(
            "sona-seen-{}-{}",
            std::process::id(),
            client_core::callstate::random_call_id()
        )),
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s.history.adopt_group_epoch(&g.epoch);
    let member = &s.history.group(&g.group_id).unwrap().members[0];
    let event = InboundEvent::GroupMessage {
        sender_identity_key: member.identity_key.clone(),
        group_id: g.group_id.clone(),
        msg_id: "m".into(),
        body: "hi".into(),
        sent_at: 1,
        expire_secs: None,
        reply: None,
        forwarded: false,
        after: None,
        sticker: None,
    };
    s.history.apply(&event);
    assert_eq!(s.history.group_unread(&g.group_id), 1);
    let dir = s.data_dir.clone();
    let inner = Arc::new(Mutex::new(s));
    for _ in 0..5 {
        mark_group_seen_inner(&inner, &g.group_id).await;
    }
    let s = inner.lock().await;
    assert_eq!(s.history.group_unread(&g.group_id), 0);
    let all = s.all_changes();
    drop(s);
    crate::cmd::queue::queue_tests::until("written", async || all.is_on_disk()).await;
    assert_eq!(writes_in(&dir), 1);
    for _ in 0..5 {
        mark_group_seen_inner(&inner, &g.group_id).await;
    }
    assert!(inner.lock().await.all_changes().is_on_disk(), "a new state");
}
