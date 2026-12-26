//! Somebody taken out of a group while its call runs: the real calls of `group_world`, with lists
//! signed by Alice's account and taken in as the delivery loop does.

use std::time::Duration;

use client_core::GroupMember;

use super::group_world::*;
use crate::engine::observed;
use crate::*;

const SOON: Duration = Duration::from_secs(20);
/// Before a leg nobody ends dies by itself (10 s without a word from its room).
const AT_ONCE: Duration = Duration::from_secs(3);
/// Longer than an owner waits before it offers a dropped pair a fresh room.
const A_WHILE: Duration = Duration::from_millis(3500);

struct Lists<'a> {
    world: &'a World,
    alice: usize,
    /// The members there were at first.
    all: Vec<GroupMember>,
}

impl<'a> Lists<'a> {
    async fn of(world: &'a World) -> Lists<'a> {
        let alice = world.mesh.alice();
        for k in 0..world.mesh.nodes.len() {
            // As the unlock has it.
            let mut s = world.inner(k).lock().await;
            if s.history.self_primary_key().is_none() {
                let key = &world.mesh.nodes[k].dev.key;
                s.history.set_self_primary_key(key);
            }
        }
        let s = world.inner(alice).lock().await;
        let all = s.history.group(&world.mesh.g.group_id).unwrap();
        let all = all.members.clone();
        drop(s);
        Lists { world, alice, all }
    }

    fn name(&self, k: usize) -> &str {
        &self.world.mesh.nodes[k].name
    }

    fn member(&self, k: usize) -> GroupMember {
        let mut all = self.all.iter();
        all.find(|m| m.username == self.name(k)).unwrap().clone()
    }

    fn without(&self, k: usize) -> Vec<GroupMember> {
        let mut members = self.all.clone();
        members.retain(|m| m.username != self.name(k));
        members
    }

    /// Alice signs `members`, and takes that in herself; the event for the others.
    async fn sign(&self, members: &[GroupMember]) -> InboundEvent {
        let g = &self.world.mesh.g;
        let inner = self.world.inner(self.alice);
        let mut s = inner.lock().await;
        let admin = s.history.group_admin(&g.group_id).unwrap().clone();
        let (client, account) = (s.client.clone().unwrap(), s.account.as_ref().unwrap());
        let epoch = client.group_membership_epoch(account, &admin, &g.group_id, members);
        let epoch = epoch.unwrap();
        crate::cmd::group_epoch::hand_on(&mut s, &epoch, None).unwrap();
        crate::cmd::own::follow(inner, &mut s, false);
        InboundEvent::GroupRosterUpdate {
            sender_identity_key: g.alice_key.clone(),
            epoch,
            name: "walks".into(),
            disappearing_secs: None,
            avatar: None,
            beside: None,
        }
    }

    async fn reaches(&self, list: &InboundEvent, whom: &[usize]) {
        for &k in whom {
            let mut s = self.world.inner(k).lock().await;
            s.history.apply(list);
            crate::cmd::own::follow(self.world.inner(k), &mut s, false);
        }
    }

    async fn nobody_hears(&self, k: usize, others: &[usize]) {
        let what = format!("{} is out of the call", self.name(k));
        let world = self.world;
        world
            .until(&what, AT_ONCE, || async {
                for &o in others {
                    if world.hears(o).await.contains(self.name(k)) {
                        return false;
                    }
                }
                world.hears(k).await.is_empty()
            })
            .await;
    }

    /// Whom the page of `k` shows in the call.
    async fn shown(&self, k: usize) -> Vec<String> {
        let s = self.world.inner(k).lock().await;
        let gc = s.group_call.as_ref().expect("in the call");
        let people = super::group_people::people(&s, gc, now_secs());
        people.into_iter().map(|p| p.username).collect()
    }
}

async fn rings(world: &World, k: usize) {
    world
        .until("it rings", SOON, || async {
            world.rings(k).await.is_some()
        })
        .await;
}

async fn quiet(world: &World, k: usize) {
    world
        .until("nothing rings", Duration::from_secs(3), || async {
            world.rings(k).await.is_none()
        })
        .await;
}

/// `starts` rings the group, and `all` are in the call.
async fn a_call(world: &World, starts: usize, all: &[usize]) -> String {
    world.call(starts).await.unwrap().unwrap();
    for &k in all.iter().filter(|k| **k != starts) {
        rings(world, k).await;
        world.answer(k).await;
    }
    world.together(all).await
}

fn others(world: &World, out: usize) -> Vec<usize> {
    let all = 0..world.mesh.nodes.len();
    all.filter(|k| *k != out).collect()
}

/// Their legs end at everybody's as the list comes, whatever their own app does, and stay ended;
/// their own app leaves by itself and says why; let in again, they get into the same call.
#[tokio::test]
async fn whoever_is_taken_out_is_out_of_the_call_and_let_in_again_can_join() {
    let world = world(4, None).await;
    let lists = Lists::of(&world).await;
    let out = (0..4).find(|k| *k != lists.alice).unwrap();
    let others = others(&world, out);
    let call = a_call(&world, lists.alice, &[0, 1, 2, 3]).await;
    let list = lists.sign(&lists.without(out)).await;
    lists.reaches(&list, &others[..]).await;
    lists.nobody_hears(out, &others).await;
    // Their app does not know yet, and tries to get back in.
    tokio::time::sleep(A_WHILE).await;
    lists.nobody_hears(out, &others).await;
    assert_eq!(world.together(&others).await, call, "the others go on");
    for &k in &others {
        assert!(!lists.shown(k).await.contains(&lists.name(out).to_string()));
    }
    assert!(world.in_call(out).await.is_some());
    observed::take();
    lists.reaches(&list, &[out]).await;
    assert_eq!(world.in_call(out).await, None, "their own app is out");
    let said = observed::take().join("\n");
    assert!(said.contains("You were removed from the group"), "{said}");
    world.call(out).await.unwrap().unwrap_err();

    let list = lists.sign(&lists.all).await;
    lists.reaches(&list, &[0, 1, 2, 3]).await;
    world.call(out).await.unwrap().unwrap();
    assert_eq!(world.together(&[0, 1, 2, 3]).await, call, "the same call");
}

/// Their own app has the list first, or they are still rung: to the page of the others they left,
/// and are not on their way back.
#[tokio::test]
async fn whoever_is_out_is_not_shown_as_coming_back() {
    for rung in [false, true] {
        let world = world(3, None).await;
        let lists = Lists::of(&world).await;
        let out = (0..3).find(|k| *k != lists.alice).unwrap();
        let others = others(&world, out);
        match rung {
            true => a_call(&world, lists.alice, &others).await,
            false => a_call(&world, lists.alice, &[0, 1, 2]).await,
        };
        observed::take();
        let mut members = lists.without(out);
        members.sort_by_key(|m| m.username.clone());
        let list = lists.sign(&members).await;
        lists.reaches(&list, &[out]).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        lists.reaches(&list, &others).await;
        tokio::time::sleep(Duration::from_millis(900)).await; // (longer than a drop is kept back)
        let said = observed::take();
        let words = said.iter().filter(|said| said.contains("peer_left"));
        let words: Vec<_> = words.filter(|w| w.contains(lists.name(out))).collect();
        assert!(!words.is_empty(), "{said:?}");
        let left = |w: &&String| w.contains(r#""reason":"left""#);
        assert!(words.iter().all(left), "{words:?}");
        for k in others {
            assert!(!lists.shown(k).await.contains(&lists.name(out).to_string()));
        }
    }
}

/// The one who started it: the call goes by their name to its end, and the others' leaves in it
/// still count.
#[tokio::test]
async fn the_starter_taken_out_leaves_a_call_that_works() {
    let world = world(4, None).await;
    let lists = Lists::of(&world).await;
    let out = (0..4).find(|k| *k != lists.alice).unwrap();
    let others = others(&world, out);
    a_call(&world, out, &[0, 1, 2, 3]).await;
    let list = lists.sign(&lists.without(out)).await;
    lists.reaches(&list, &[0, 1, 2, 3]).await;
    lists.nobody_hears(out, &others).await;
    assert_eq!(world.in_call(out).await, None);
    let (leaves, stays) = (others[0], others[1]);
    world.hang_up(leaves).await;
    world
        .until("the leave is taken", SOON, || async {
            let s = world.inner(stays).lock().await;
            let gc = s.group_call.as_ref().unwrap();
            gc.departed.contains(lists.name(leaves))
        })
        .await;
    world.call(leaves).await.unwrap().unwrap();
    world.together(&others).await;
}

/// Somebody added after the starter was taken out has never heard of them, and gets into the call
/// that goes by their name all the same; hears the others leave it; and gets back in.
#[tokio::test]
async fn somebody_added_after_the_starter_is_out_gets_into_the_call() {
    let world = world(4, None).await;
    let lists = Lists::of(&world).await;
    let rest = others(&world, lists.alice);
    let (starts, stays, new) = (rest[0], rest[1], rest[2]);
    let at_first = lists.without(new);
    let list = lists.sign(&at_first).await;
    lists.reaches(&list, &[starts, stays]).await;
    let call = a_call(&world, starts, &[starts, stays, lists.alice]).await;
    let mut left = at_first.clone();
    left.retain(|m| m.username != lists.name(starts));
    let list = lists.sign(&left).await;
    lists.reaches(&list, &[starts, stays]).await;
    lists.nobody_hears(starts, &[stays, lists.alice]).await;
    left.push(lists.member(new));
    let list = lists.sign(&left).await;
    lists.reaches(&list, &[stays, new]).await;
    {
        let (mut s, id) = (world.inner(new).lock().await, &world.mesh.g.group_id);
        // As it is for one who has only ever had this list.
        s.history.set_for_group(id, |g| g.absent.clear());
        assert!(s.history.gone_from_group(id).members.is_empty());
    }
    let all = [lists.alice, stays, new];
    world.call(new).await.unwrap().unwrap();
    assert_eq!(world.together(&all).await, call, "the call that runs");
    world.hang_up(stays).await;
    world
        .until("the leave is taken", SOON, || async {
            let s = world.inner(new).lock().await;
            let gc = s.group_call.as_ref().unwrap();
            gc.departed.contains(lists.name(stays))
        })
        .await;
    world.hang_up(new).await;
    world.call(new).await.unwrap().unwrap();
    assert_eq!(world.together(&[lists.alice, new]).await, call);
    world.call(stays).await.unwrap().unwrap();
    assert_eq!(world.together(&all).await, call);
}

/// Taken out while they are rung: the starter's word stops their ring before they have the list;
/// let in again, the group's button gets into the call that runs.
#[tokio::test]
async fn whoever_is_taken_out_while_rung_rings_no_more() {
    let world = world(3, None).await;
    let lists = Lists::of(&world).await;
    let out = (0..3).find(|k| *k != lists.alice).unwrap();
    let others = others(&world, out);
    let call = a_call(&world, lists.alice, &others).await;
    rings(&world, out).await;
    let list = lists.sign(&lists.without(out)).await;
    quiet(&world, out).await;
    lists.reaches(&list, &[0, 1, 2]).await;
    let list = lists.sign(&lists.all).await;
    lists.reaches(&list, &[0, 1, 2]).await;
    world.call(out).await.unwrap().unwrap();
    assert_eq!(world.together(&[0, 1, 2]).await, call);
}

/// The list alone does it too, for a ring and for an answer nobody has decided.
#[tokio::test]
async fn our_own_ring_and_answer_end_with_the_list() {
    for answers in [false, true] {
        let world = world(3, None).await;
        let lists = Lists::of(&world).await;
        let out = (0..3).find(|k| *k != lists.alice).unwrap();
        world.call(lists.alice).await.unwrap().unwrap();
        rings(&world, out).await;
        world.hold(None, None);
        if answers {
            world.answer(out).await;
            assert!(world.inner(out).lock().await.group_claiming.is_some());
        }
        let list = lists.sign(&lists.without(out)).await;
        lists.reaches(&list, &[out]).await;
        assert_eq!(world.rings(out).await, None);
        assert!(world.inner(out).lock().await.group_claiming.is_none());
        // What was still on its way to them rings no more.
        world.let_through();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(world.rings(out).await, None);
        assert_eq!(world.in_call(out).await, None);
        // Nor does the next call, by somebody who has not heard that they are out.
        world.hang_up(lists.alice).await;
        let late = 3 - out - lists.alice;
        quiet(&world, late).await;
        world.call(late).await.unwrap().unwrap();
        rings(&world, lists.alice).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(world.rings(out).await, None);
    }
}

/// Somebody still ringing holds the offer of one who is taken out: answered, the ring leads to the
/// others only; with nobody else in the call it stops.
#[tokio::test]
async fn an_offer_of_somebody_taken_out_is_not_taken_up() {
    let world = world(4, None).await;
    let lists = Lists::of(&world).await;
    let rest: Vec<usize> = (0..4).filter(|k| *k != lists.alice).collect();
    let (out, late, last) = (rest[0], rest[1], rest[2]);
    a_call(&world, out, &[out, lists.alice]).await;
    rings(&world, late).await;
    rings(&world, last).await;
    let held = |k: usize| {
        let inner = world.inner(k).clone();
        async move {
            inner
                .lock()
                .await
                .group_incoming
                .as_ref()
                .map(|o| o.offers.len())
        }
    };
    world
        .until("both offers", SOON, || async {
            held(late).await == Some(2) && held(last).await == Some(2)
        })
        .await;
    let list = lists.sign(&lists.without(out)).await;
    lists.reaches(&list, &[late, last]).await;
    assert_eq!(held(late).await, Some(1));
    world.answer(late).await;
    world.together(&[lists.alice, late]).await;
    tokio::time::sleep(A_WHILE).await;
    lists.nobody_hears(out, &[lists.alice, late]).await;
}

/// The member is in it on a linked device, or has their linked device beside: the same.
#[tokio::test]
async fn a_linked_device_goes_with_its_account() {
    let world = world(3, Some("bob")).await;
    let lists = Lists::of(&world).await;
    let bob = (0..3).find(|k| lists.name(*k) == "bob").unwrap();
    let (tablet, others) = (3, [others(&world, bob)[0], others(&world, bob)[1]]);
    a_call(&world, lists.alice, &[others[0], others[1], tablet]).await;
    let list = lists.sign(&lists.without(bob)).await;
    lists.reaches(&list, &others).await;
    lists.nobody_hears(tablet, &others).await;
    lists.reaches(&list, &[bob, tablet]).await;
    assert_eq!(world.in_call(tablet).await, None);
}

/// A new name with a new key nobody can place, somebody added, the list from before once more, a
/// group not known here: everybody goes on hearing everybody.
#[tokio::test]
async fn what_is_no_removal_ends_nobodys_leg() {
    let world = world(3, None).await;
    let lists = Lists::of(&world).await;
    let all = [0, 1, 2];
    let moved = (0..3).find(|k| *k != lists.alice).unwrap();
    let call = a_call(&world, lists.alice, &all).await;
    let mut newcomer = lists.all.clone();
    newcomer.push(GroupMember {
        username: "erin".into(),
        identity_key: "key-erin".into(),
    });
    let mut renamed = newcomer.clone();
    for m in renamed
        .iter_mut()
        .filter(|m| m.username == lists.name(moved))
    {
        (m.username, m.identity_key) = ("another.name".into(), "another-key".into());
    }
    let first = lists.sign(&newcomer).await;
    lists.reaches(&first, &all).await;
    let second = lists.sign(&renamed).await;
    let listeners = others(&world, moved);
    lists.reaches(&second, &listeners).await;
    lists.reaches(&first, &listeners).await;
    for k in all {
        let mut s = world.inner(k).lock().await;
        let gc = s.group_call.as_ref().unwrap();
        assert_eq!(gc.leg_ends.len(), 2, "every leg can be ended");
        assert!(gc.departed.is_empty(), "{:?}", gc.departed);
        // (Somebody in the call whom the list does not have, or a device that is nobody's.)
        gc.connected
            .lock()
            .unwrap()
            .insert("a-stranger".into(), "?".into());
        crate::cmd::own::follow(world.inner(k), &mut s, false);
        let gc = s.group_call.as_ref().unwrap();
        assert!(gc.departed.is_empty(), "{:?}", gc.departed);
        gc.connected.lock().unwrap().remove("a-stranger");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.together(&all).await, call);
}

/// Leaving the group ends the call for whoever leaves, by the command itself, and for the others by
/// that leave; a removal by the command does it on the admin's own device.
#[tokio::test]
async fn leaving_the_group_leaves_its_call() {
    let world = world(3, None).await;
    let lists = Lists::of(&world).await;
    let group_id = world.mesh.g.group_id.clone();
    let mut rest = others(&world, lists.alice);
    let (leaves, removed) = (rest.remove(0), rest.remove(0));
    a_call(&world, lists.alice, &[0, 1, 2]).await;
    crate::cmd::group_changes::leave_group_inner(world.inner(leaves), &group_id)
        .await
        .unwrap();
    assert_eq!(world.in_call(leaves).await, None);
    lists.nobody_hears(leaves, &[lists.alice, removed]).await;
    // Told by a leave of the call too, which every version takes.
    world
        .until("the leave is heard", AT_ONCE, || async {
            for k in [lists.alice, removed] {
                let s = world.inner(k).lock().await;
                let gc = s.group_call.as_ref().unwrap();
                if !gc.departed.contains(lists.name(leaves)) {
                    return false;
                }
            }
            true
        })
        .await;
    let remove = crate::cmd::group_members::remove_group_member_inner;
    remove(world.inner(lists.alice), &group_id, lists.name(removed))
        .await
        .unwrap();
    lists.nobody_hears(removed, &[lists.alice]).await;
}

/// What was under way for them as the list came (a leg being joined, their offer being taken up,
/// our offers to everybody) stops there.
#[tokio::test]
async fn nothing_under_way_brings_them_back() {
    let world = world(3, None).await;
    let lists = Lists::of(&world).await;
    // (The room of the pair is theirs to offer: the smaller key owns it.)
    let me = 2;
    let out = (0..2).find(|k| *k != lists.alice).unwrap();
    let rest = [out, 1 - out];
    let call = a_call(&world, lists.alice, &[0, 1, 2]).await;
    let list = lists.sign(&lists.without(out)).await;
    lists.reaches(&list, &[me, 1 - out]).await;
    lists.nobody_hears(out, &[me, 1 - out]).await;
    let (inner, client) = (
        world.inner(me).clone(),
        world.mesh.nodes[me].dev.client.clone(),
    );
    let key = world.mesh.nodes[out].dev.key.clone();
    let room = super::group_test_mesh::ticket;
    let (id, secret) = room();
    let offer = Some((id.clone(), secret.clone()));
    let name = lists.name(out).to_string();
    super::group::establish_group_leg(
        inner.clone(),
        client.clone(),
        call.clone(),
        key.clone(),
        name.clone(),
        offer,
    )
    .await;
    let joined = super::group_legs::join_leg(
        inner.clone(),
        client.clone(),
        call.clone(),
        key.clone(),
        id,
        secret,
        true,
    );
    assert!(!joined.await, "no leg for them");
    let (ring, by, until) = {
        let s = inner.lock().await;
        let gc = s.group_call.as_ref().unwrap();
        assert!(gc.recovering.is_empty() && !gc.legs_added.contains(&key));
        assert!(!gc.leg_ends.contains_key(&key));
        (gc.ring_id.clone(), gc.coordinator.clone(), gc.deadline)
    };
    let group_id = &world.mesh.g.group_id;
    let everybody: Vec<GroupMember> = rest.iter().map(|k| lists.member(*k)).collect();
    let offered = super::group_control::send_offers_for_group(
        &inner, &client, group_id, &call, &ring, &by, until, &everybody,
    );
    let offered: Vec<String> = offered.await.unwrap().into_keys().collect();
    assert_eq!(offered, [lists.name(1 - out)]);
}
