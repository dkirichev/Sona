//! Something is done to a group without a network, and the others do something meanwhile. What the
//! relay has of that is read before the group is told anything, and what it is told then takes
//! nobody back in who left, and leaves everybody with the same.

use std::time::Duration;

use super::chat::set_group_timer_inner;
use super::group_changes::{leave_group_inner, rename_group_inner, set_group_avatar_inner};
use super::group_circle::{circle, known, quiet, started, view, Circle, Which};
use super::group_members::{add_to_group_inner, remove_group_member_inner};
use super::queue::queue_devices_tests::bobs_new_device;
use super::queue::queue_tests::{came_back, on_disk, out, until};
use crate::call::test_relay::{room_recorder, Net};
use crate::delivery_link::{all_is_read, all_is_read_for_tests};
use crate::*;

/// Alice's group with Bob and these, all told.
async fn with(others: &[&str]) -> Circle {
    let c = circle().await;
    for who in others {
        add_to_group_inner(&c.t.inner, &c.group_id, who)
            .await
            .unwrap();
    }
    let hi = says(&c, &c.t.inner, "hi").await;
    c.with(out(&c.t.inner, &hi)).await;
    c.told().await;
    c
}

async fn says(c: &Circle, inner: &Arc<Mutex<Session>>, text: &str) -> String {
    let sent = cmd::groups::send_group_inner(inner, c.group_id.clone(), text.into(), None);
    sent.await.unwrap().msg_id
}

/// Alice's phone hears what the relay has for it, as after an unlock.
struct Listening(tokio::sync::watch::Sender<bool>);

impl Drop for Listening {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

async fn listens(c: &Circle) -> Listening {
    let (stop, stopped) = tokio::sync::watch::channel(false);
    c.t.asked.mail.open();
    let (inner, client) = (c.t.inner.clone(), c.t.client.clone());
    inner.lock().await.caught_up = None;
    drop(spawn_delivery_loop(
        inner, client, stopped, None, None, false,
    ));
    c.with(until("all is read", async || {
        all_is_read(&*c.t.inner.lock().await)
    }))
    .await;
    // (It asks our own other device what is set there, the first time: not in the middle of a test.)
    c.told().await;
    Listening(stop)
}

/// Alice's network is back, and her device has word of it.
fn back(c: &Circle) {
    c.t.asked.set_net(Net::Up);
    eng().nudge_network();
}

/// Bob's phone, a session of its own at a relay of its own, with everything it was sent.
async fn bobs_phone(c: &Circle) -> (Arc<Mutex<Session>>, crate::call::test_relay::Asked) {
    let has = c.has(("bob", 0));
    let (client, asked) = room_recorder();
    let id = client_core::callstate::random_call_id();
    let mut s = Session {
        data_dir: std::env::temp_dir().join(format!("sona-bob-{}-{id}", std::process::id())),
        client: Some(client),
        multi_device: true,
        account: Some(has.account),
        history: has.history,
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    all_is_read_for_tests(&mut s);
    s.persist().unwrap();
    (Arc::new(Mutex::new(s)), asked)
}

/// Bob does `n` things to the group on his phone: what of that is for Alice's phone.
async fn bob_does(
    c: &Circle,
    n: usize,
    doing: impl AsyncFnOnce(&Arc<Mutex<Session>>),
) -> Vec<client_core::Envelope> {
    let (bob, asked) = bobs_phone(c).await;
    let client = bob.lock().await.client.clone().unwrap();
    let alices = identity_hash_for("alice");
    let hers = || {
        let posted = asked.posted.lock().unwrap().clone().into_iter();
        let hers = posted.filter(|e| e["to"] == *alices);
        let hers = hers.map(|e| serde_json::from_value(e).unwrap());
        hers.collect::<Vec<client_core::Envelope>>()
    };
    known(c, &client, async {
        doing(&bob).await;
        until("alice is told", async || hers().len() >= n).await;
    })
    .await;
    hers()
}

async fn bob_leaves(c: &Circle) -> client_core::Envelope {
    let told = bob_does(c, 1, async |bob| {
        leave_group_inner(bob, &c.group_id).await.unwrap();
    });
    told.await.remove(0)
}

fn bobs_key(c: &Circle) -> String {
    c.device(("bob", 0)).row.identity_key.clone()
}

fn members(h: &History, group: &str) -> Vec<String> {
    let g = h.group(group).expect("the group");
    let mut names: Vec<String> = g.members.iter().map(|m| m.username.clone()).collect();
    names.sort();
    names
}

fn wrote(h: &History, group: &str, body: &str) -> bool {
    let g = h.group(group);
    g.is_some_and(|g| g.messages.iter().any(|m| m.body == body))
}

fn posted_to(c: &Circle, which: Which) -> usize {
    let mailbox = &c.device(which).mailbox;
    let posted = c.t.asked.posted.lock().unwrap();
    posted.iter().filter(|e| e["to"] == **mailbox).count()
}

/// Everybody's list is `names`; Bob, who left, was sent nothing since `before`.
fn all_have(c: &Circle, names: &[&str], before: [usize; 2]) {
    let bobs = [("bob", 0), ("bob", 1)].map(|which| posted_to(c, which));
    assert_eq!(bobs, before, "bob is told something");
    for which in [("alice", 0), ("dave", 0)] {
        let has = c.has(which).history;
        assert_eq!(members(&has, &c.group_id), names, "{which:?}");
    }
}

/// Alice takes Carol off the group without a network, and Bob leaves meanwhile. With the network
/// there again Alice's phone reads that before it tells anybody: Bob is told nothing of a group he
/// does not have, nobody has him or Carol on their list, and neither gets what is written then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_left_while_the_admin_was_away_stays_out() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    c.t.asked.set_net(Net::Down);
    until("the connection is lost", async || {
        !all_is_read(&*inner.lock().await)
    })
    .await;
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    let bye = bob_leaves(&c).await;
    c.t.asked.mail.put(&bye);
    back(&c);
    c.told().await;
    let after = c.with(async {
        let id = says(&c, inner, "after that").await;
        out(inner, &id).await;
    });
    after.await;
    assert_eq!(
        members(&inner.lock().await.history, group),
        ["alice", "dave"]
    );
    all_have(&c, &["alice", "dave"], before);
    assert!(wrote(&c.has(("dave", 0)).history, group, "after that"));
    let carol = c.has(("carol", 0)).history;
    assert!(carol.group(group).unwrap().left && !wrote(&carol, group, "after that"));
}

/// The process dies just before any step of any write from the moment it is read that Bob left.
/// What starts from the files as they were then ends with the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_left_stays_out_whenever_the_process_ends() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let bye = bob_leaves(&c).await;
    c.t.asked.set_net(Net::Down);
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    {
        let mut s = inner.lock().await;
        let frame = serde_json::json!({ "type": "message", "envelope": bye }).to_string();
        let account = s.account.as_mut().unwrap();
        let client_core::Decoded::Event { event, .. } = client_core::decode_frame(&frame, account)
        else {
            panic!("alice cannot open it");
        };
        s.history.apply(&event);
        s.persist().unwrap();
    }
    assert!(on_disk(inner).await.list_has_who_left(group));
    let moments = c.moments().await;
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    c.told().await;
    all_have(&c, &["alice", "dave"], before);
    let moments = std::mem::take(&mut *moments.lock().unwrap());
    let posted = std::mem::take(&mut *c.t.asked.posted.lock().unwrap());
    assert!(moments.len() > 3, "{}", moments.len());
    let mut kept = Vec::new(); // (a session's address is its name in the tasks' lists)
    for (at, (dir, had)) in moments.into_iter().enumerate() {
        let s = started(&c, &dir).await;
        let client = s.lock().await.client.clone().unwrap();
        *c.t.asked.posted.lock().unwrap() = posted[..had].to_vec();
        known(&c, &client, async {
            // (What is said next would seal with a key used before, were one not on the disk.)
            rename_group_inner(&s, group, "after that").await.unwrap();
            came_back(&s).await;
            quiet(&s).await;
        })
        .await;
        println!("{at}: {had} posted before");
        all_have(&c, &["alice", "dave"], before);
        let shown = |h: &History, alices| view(h, group, &c.t.alice_key, alices);
        let here = shown(&s.lock().await.history, true);
        assert_eq!(shown(&c.has(("alice", 0)).history, true), here, "at {at}");
        assert!(c.has(("carol", 0)).history.group(group).unwrap().left);
        std::fs::remove_dir_all(dir).unwrap();
        kept.push(s);
    }
}

/// The relay answers requests, and what waits there for this device is not read yet: who is in the
/// group, and what it is called, is told nobody, nor what was written after that. A reaction does
/// not depend on what others did, and goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_that_others_may_have_changed_is_told_before_that_is_read() {
    let c = with(&["dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let id = inner.lock().await.history.group(group).unwrap().messages[0]
        .msg_id
        .clone();
    let had = posted_to(&c, ("dave", 0));
    inner.lock().await.caught_up = None;
    super::reactions::react_group_inner(inner, group, &id, "👍", true)
        .await
        .unwrap();
    c.told().await;
    assert_eq!(posted_to(&c, ("dave", 0)), had + 1);
    rename_group_inner(inner, group, "walks").await.unwrap();
    c.with(tokio::time::sleep(Duration::from_millis(1500)))
        .await;
    assert_eq!(posted_to(&c, ("dave", 0)), had + 1, "a new name");
    add_to_group_inner(inner, group, "carol").await.unwrap();
    says(&c, inner, "welcome").await;
    c.with(tokio::time::sleep(Duration::from_millis(1500)))
        .await;
    assert_eq!(posted_to(&c, ("dave", 0)), had + 1, "a new member");
    all_is_read_for_tests(&mut *inner.lock().await);
    cmd::queue::kick(inner, group, true);
    c.told().await;
    let carol = c.has(("carol", 0));
    assert!(wrote(&carol.history, group, "welcome"));
    assert_eq!(carol.history.group(group).unwrap().name, "walks");
}

/// The network is gone for a while and nothing says so: the delivery socket looks as it did, and a
/// change that could not be told is the first sign. When requests get through again, that Bob left
/// is still on its way over that socket. It is waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_that_says_nothing_is_not_taken_for_one_with_nothing_to_say() {
    use std::sync::atomic::Ordering;
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    c.t.asked.mail.freeze();
    c.t.asked.kt_silent.store(true, Ordering::SeqCst);
    c.t.asked.drop_posts(usize::MAX);
    assert!(all_is_read(&*inner.lock().await));
    let refused = c.t.asked.kt_refused.load(Ordering::SeqCst);
    c.with(async {
        remove_group_member_inner(inner, group, "carol")
            .await
            .unwrap();
        until("the relay was asked", async || {
            c.t.asked.kt_refused.load(Ordering::SeqCst) > refused
        })
        .await;
        until("the socket is in doubt", async || {
            !all_is_read(&*inner.lock().await)
        })
        .await;
    })
    .await;
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.mail.put(&bob_leaves(&c).await);
    c.t.asked.kt_silent.store(false, Ordering::SeqCst);
    c.t.asked.drop_posts(0);
    // (Longer than it waits to try again.)
    c.with(tokio::time::sleep(Duration::from_secs(4))).await;
    assert_eq!(posted_to(&c, ("dave", 0)), had, "told too early");
    c.t.asked.mail.thaw();
    c.told().await;
    all_have(&c, &["alice", "dave"], before);
}

/// The network is gone for some seconds: no request has to be given up, and nothing casts a doubt on
/// the delivery socket. What was sent there meanwhile comes after the answers to requests, and is
/// waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_of_seconds_is_one_too() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.mail.freeze();
    c.with(async {
        remove_group_member_inner(inner, group, "carol")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
    })
    .await;
    assert_eq!(posted_to(&c, ("dave", 0)), had, "told too early");
    c.t.asked.mail.put(&bob_leaves(&c).await);
    c.t.asked.mail.thaw();
    c.told().await;
    all_have(&c, &["alice", "dave"], before);
}

/// The same, and the outage begins once the relay has answered on the delivery socket: what is held up
/// then is the look at everybody's devices.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_while_devices_are_looked_up_is_one_too() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.hold_kt_heads();
    let left = bob_leaves(&c).await;
    c.with(async {
        remove_group_member_inner(inner, group, "carol")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            c.t.asked
                .kt_holding
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
        );
        c.t.asked.mail.freeze();
        c.t.asked.mail.put(&left);
        c.t.asked.hold_kt_reads(None);
        tokio::time::sleep(Duration::from_secs(1)).await;
    })
    .await;
    assert_eq!(posted_to(&c, ("dave", 0)), had, "told too early");
    c.t.asked.mail.thaw();
    c.told().await;
    all_have(&c, &["alice", "dave"], before);
}

/// On a line where every answer takes seconds, the group is told once one is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_with_slow_answers_is_no_outage() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.mail.answer_after(Duration::from_secs(5));
    c.with(async {
        remove_group_member_inner(inner, group, "carol")
            .await
            .unwrap();
        until("told", async || posted_to(&c, ("dave", 0)) > had).await;
    })
    .await;
    c.told().await;
}

/// The delivery socket is dead for good and nothing says so (the computer woke up in another network):
/// it is given up for another one, and what waited there is read before the group is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_that_stays_dead_holds_a_group_up_for_seconds() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    c.t.asked.mail.freeze_these();
    c.t.asked.mail.put(&bob_leaves(&c).await);
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    let told = tokio::time::timeout(Duration::from_secs(40), c.told()).await;
    assert!(told.is_ok(), "not told");
    all_have(&c, &["alice", "dave"], before);
}

/// Something between here and the relay takes the pings away. A socket opened since says as much.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_that_swallows_pings_still_tells_a_group() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.mail.answer_after(Duration::MAX);
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    // (20 s until the socket is given up; twice that on a full machine.)
    let told = tokio::time::timeout(Duration::from_secs(90), c.told()).await;
    assert!(told.is_ok(), "not told");
    assert!(posted_to(&c, ("dave", 0)) > had);
}

/// Bob links a tablet, and leaves the group on it: nobody has heard of that tablet. Whose it is
/// comes with his devices, and that is what the list goes by.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_left_on_a_device_nobody_knew_stays_out_as_well() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    c.t.asked.set_net(Net::Down);
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    let (tablet, _) = bobs_new_device(&c.t).await;
    c.bobs_more.lock().unwrap().push(tablet.clone());
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    {
        let mut s = inner.lock().await;
        s.history.apply(&InboundEvent::GroupMemberLeft {
            sender_identity_key: tablet.identity_key,
            group_id: group.into(),
            epoch: None,
        });
        assert_eq!(members(&s.history, group), ["alice", "bob", "dave"]);
    }
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    c.told().await;
    all_have(&c, &["alice", "dave"], before);
}

/// Bob left, and Alice let him in again before anybody had heard of either: he is in, with one list,
/// everybody has him, and he gets what is written then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_is_let_in_again_after_leaving_is_in() {
    let c = with(&["carol", "dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    c.t.asked.set_net(Net::Down);
    remove_group_member_inner(inner, group, "carol")
        .await
        .unwrap();
    let had = posted_to(&c, ("bob", 0));
    inner
        .lock()
        .await
        .history
        .apply(&InboundEvent::GroupMemberLeft {
            sender_identity_key: bobs_key(&c),
            group_id: group.into(),
            epoch: None,
        });
    add_to_group_inner(inner, group, "bob").await.unwrap();
    says(&c, inner, "welcome back").await;
    c.t.asked.set_net(Net::Up);
    came_back(inner).await;
    c.told().await;
    assert_eq!(posted_to(&c, ("bob", 0)), had + 2);
    for which in [("alice", 0), ("dave", 0), ("bob", 0), ("bob", 1)] {
        let has = c.has(which).history;
        assert_eq!(members(&has, group), ["alice", "bob", "dave"], "{which:?}");
        assert!(wrote(&has, group, "welcome back"), "{which:?}");
    }
}

/// Alice renames the group without a network. Bob, who has one, does so after her, and sets a timer
/// and a picture; then she sets a timer as well. Hers are the last ones told, but the later of two
/// is what every device shows: his name and her timer, on the one she did it on too. Carol, whom she
/// let in before that, gets the group as it is by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_what_two_set_apart_everybody_ends_with_the_same() {
    let c = with(&["dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    c.t.asked.set_net(Net::Down);
    until("the connection is lost", async || {
        !all_is_read(&*inner.lock().await)
    })
    .await;
    add_to_group_inner(inner, group, "carol").await.unwrap();
    rename_group_inner(inner, group, "walks").await.unwrap();
    let picture = Some("data:image/png;base64,iVBORw0KGgo=".to_string());
    let his = bob_does(&c, 3, async |bob| {
        rename_group_inner(bob, group, "swims").await.unwrap();
        set_group_timer_inner(bob, group, Some(3600)).await.unwrap();
        let picture = picture.clone();
        set_group_avatar_inner(bob, group, picture).await.unwrap();
    });
    let his = his.await;
    set_group_timer_inner(inner, group, Some(60)).await.unwrap();
    his.iter().for_each(|envelope| c.t.asked.mail.put(envelope));
    back(&c);
    c.told().await;
    until("his are read", async || {
        c.t.asked.mail.acked().len() == his.len()
    })
    .await;
    let settings = |h: &History| {
        let g = h.group(group).unwrap();
        (g.name.clone(), g.disappearing_secs, g.avatar.clone())
    };
    let shown = ("swims".to_string(), Some(60), picture);
    {
        let s = inner.lock().await;
        assert_eq!(settings(&s.history), shown);
        let lines = &s.history.group(group).unwrap().messages;
        let timer = timer_label(Some(3600));
        let his = |m: &&StoredMessage| m.system && m.body == timer;
        assert_eq!(lines.iter().find(his).map(|m| &m.body), None);
    }
    assert_eq!(settings(&c.has(("carol", 0)).history), shown);
    // What her phone told the others: her timer, and nothing of a name that is not hers any more.
    // (His he told them himself, which `has` does not know of.)
    for which in [("alice", 0), ("dave", 0), ("bob", 1)] {
        let has = c.has(which);
        assert_eq!(settings(&has.history).1, shown.1, "{which:?}");
        let renamed = |e: &InboundEvent| matches!(e, InboundEvent::GroupRenamed { .. });
        assert!(!has.events.iter().any(renamed), "{which:?}");
    }
}

/// The relay closes the delivery socket, as when it is updated. From then on nothing counts as read
/// here, and not only once another socket is tried, which takes longer each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_counts_as_read_from_when_the_socket_ends() {
    let c = with(&["dave"]).await;
    let inner = &c.t.inner;
    let _on = listens(&c).await;
    // The first try to open another one comes after 700 ms at the least. (Several times: a busy
    // machine may take that long to hear of the end.)
    const BEFORE_THAT: Duration = Duration::from_millis(500);
    let mut took = Vec::new();
    for _ in 0..6 {
        c.t.asked.mail.cut();
        let since = tokio::time::Instant::now();
        let counts = async || crate::delivery_link::caught_up(&*inner.lock().await).is_some();
        while counts().await && since.elapsed() < 4 * BEFORE_THAT {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        took.push(since.elapsed());
        if since.elapsed() < BEFORE_THAT {
            return;
        }
        until("another socket is there", async || {
            all_is_read(&*inner.lock().await)
        })
        .await;
    }
    panic!("it went on counting: {took:?}");
}

/// A long backlog: the socket is up, and what waited at the relay takes its time to arrive. The group
/// has been tried in vain for a while, and would be again in half a minute. It is told as soon as
/// the relay says that everything is in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_is_told_as_soon_as_the_backlog_is_in() {
    let c = with(&["dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let had = posted_to(&c, ("dave", 0));
    c.t.asked.mail.hold_ready(true);
    c.t.asked.mail.open();
    inner.lock().await.caught_up = None;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let client = c.t.client.clone();
    drop(spawn_delivery_loop(
        inner.clone(),
        client,
        stopped,
        None,
        None,
        false,
    ));
    let _on = Listening(stop);
    until("the socket is up", async || c.t.asked.mail.sockets() == 1).await;
    rename_group_inner(inner, group, "walks").await.unwrap();
    // Each of these is a try, and the pause after it is twice the one before.
    for _ in 0..8 {
        c.with(tokio::time::sleep(Duration::from_millis(200))).await;
        cmd::queue::kick(inner, group, true);
    }
    c.with(tokio::time::sleep(Duration::from_millis(500))).await;
    assert_eq!(posted_to(&c, ("dave", 0)), had, "told too early");
    c.t.asked.mail.hold_ready(false);
    let told = tokio::time::timeout(Duration::from_secs(8), c.told()).await;
    assert!(told.is_ok(), "not told");
    assert!(posted_to(&c, ("dave", 0)) > had);
}

/// Alice's device signs a list by itself, as Dave's leave crossed the last one. Bob's leave is still
/// on its way over a socket that has gone quiet, which nothing has noticed. It is waited for, and
/// one list is signed without the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_signed_by_itself_waits_for_what_is_on_its_way() {
    let c = with(&["dave", "carol"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    let signed = async || {
        let s = inner.lock().await;
        s.history.group_admin(group).unwrap().epoch_seq
    };
    let first = signed().await;
    let bye = bob_leaves(&c).await;
    c.t.asked.mail.freeze();
    c.t.asked.mail.put(&bye);
    {
        let mut s = inner.lock().await;
        s.history.apply(&InboundEvent::GroupMemberLeft {
            sender_identity_key: c.device(("dave", 0)).row.identity_key.clone(),
            group_id: group.into(),
            epoch: Some(first - 1),
        });
        assert!(all_is_read(&s), "nothing speaks against the socket");
        let client = s.client.clone().unwrap();
        crate::group_list::kick(inner, &client, &mut s);
    }
    c.with(tokio::time::sleep(Duration::from_secs(5))).await;
    assert_eq!(signed().await, first, "signed too early");
    c.t.asked.mail.thaw();
    let both = until("a list without the two", async || {
        let s = inner.lock().await;
        members(&s.history, group) == ["alice", "carol"]
            && s.history.group_admin(group).unwrap().epoch_seq > first
    });
    c.with(both).await;
    c.told().await;
    assert_eq!(signed().await, first + 1);
    assert_eq!(
        members(&c.has(("carol", 0)).history, group),
        ["alice", "carol"]
    );
}

/// Alice, whose key signs the list, adds Carol without a network and leaves the group. Bob leaves it
/// meanwhile. Those who are left end with a list that has neither, and Bob is told nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_who_leaves_as_well_brings_nobody_back() {
    let c = with(&["dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let _on = listens(&c).await;
    c.t.asked.set_net(Net::Down);
    until("the connection is lost", async || {
        !all_is_read(&*inner.lock().await)
    })
    .await;
    add_to_group_inner(inner, group, "carol").await.unwrap();
    leave_group_inner(inner, group).await.unwrap();
    let before = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    let bye = bob_leaves(&c).await;
    c.t.asked.mail.put(&bye);
    back(&c);
    c.told().await;
    let bobs = [("bob", 0), ("bob", 1)].map(|which| posted_to(&c, which));
    assert_eq!(bobs, before, "bob is told something");
    for which in [("carol", 0), ("dave", 0)] {
        let has = c.has(which).history;
        assert_eq!(members(&has, group), ["carol", "dave"], "{which:?}");
    }
    assert!(inner.lock().await.history.group(group).is_none());
}

/// Alice lets Carol in while Bob renames the group, which she has not heard of. Her list shows that
/// to Bob's phone, and it goes about telling Carol as soon as it has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_is_let_in_while_something_changes_is_told_of_it() {
    let c = with(&["dave"]).await;
    let (inner, group) = (&c.t.inner, c.group_id.as_str());
    let (bob, _his_relay) = bobs_phone(&c).await;
    rename_group_inner(&bob, group, "swims").await.unwrap();
    {
        // (Everybody has been told of that by now.)
        let mut s = bob.lock().await;
        let told = s.history.export_plaintext();
        let mut told: serde_json::Value = serde_json::from_slice(&told).unwrap();
        told.as_object_mut().unwrap().remove("group_changes");
        s.history = History::import_plaintext(told.to_string().as_bytes()).unwrap();
        let signs = s.account.as_ref().unwrap().ratchet_ref().signing_key();
        s.history.know_this_device(&bobs_key(&c), &signs);
        assert!(s.history.groups_to_tell().is_empty());
    }
    let had = c.t.asked.posted.lock().unwrap().len();
    add_to_group_inner(inner, group, "carol").await.unwrap();
    c.told().await;
    let to_bob = c.device(("bob", 0)).mailbox.clone();
    let posted = c.t.asked.posted.lock().unwrap()[had..].to_vec();
    let mut frames: std::collections::VecDeque<String> = posted
        .iter()
        .filter(|e| e["to"] == *to_bob)
        .map(|e| serde_json::json!({ "type": "message", "envelope": e }).to_string())
        .collect();
    assert!(!frames.is_empty(), "the list is for him too");
    let mut s = bob.lock().await;
    let client = s.client.clone().unwrap();
    let mut owed = Vec::new();
    while !frames.is_empty() {
        let taken = crate::receive::take(&mut s, &client, &mut frames).unwrap();
        owed.extend(taken.owed);
    }
    assert_eq!(
        members(&s.history, group),
        ["alice", "bob", "carol", "dave"]
    );
    assert_eq!(s.history.group(group).unwrap().name, "swims");
    assert!(owed.contains(&(group.to_string(), true)), "{owed:?}");
    assert!(s.history.groups_to_tell().contains(&group.to_string()));
}

/// A setting changed on a device that has just been linked, before its first unlock, was set by that
/// device, as it is for everybody who is told of it: else they would not be the same change.
#[tokio::test]
async fn a_device_that_was_just_linked_goes_by_its_own_key() {
    let _device = crate::test_device::share().await;
    let c = with(&[]).await;
    let group = c.group_id.as_str();
    let mut s = c.t.inner.lock().await;
    // As linking leaves it: the account's history, on another device than its main one.
    let account = s.account.take().unwrap();
    let its = account.ratchet_ref().identity_key();
    let kept = serde_json::to_value(&s.history).unwrap();
    let mut history: History = serde_json::from_value(kept).unwrap();
    history.set_self_primary_key("the main device's");
    history.set_self_device(&"c0".repeat(16), false);
    cmd::setup::begin_here(&mut s, account, history);
    assert!(s.history.rename_group(group, "walks"));
    let news = client_core::history::GroupNews::Renamed { name: "walks" };
    assert!(s.history.tell_group(group, news, now_secs()));
    let set = s.history.group(group).unwrap().set.name.clone().unwrap();
    assert_eq!(set.by, its);
}
