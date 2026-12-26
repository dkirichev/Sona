//! Two calls of one group with people in both ([`super::group_other`]).

use std::time::Duration;

use super::group_other::{other, switch};
use super::group_world::*;

const SOON: Duration = Duration::from_secs(20);

/// Whom device `k` is told of in another call.
async fn told(world: &World, k: usize) -> Vec<String> {
    let s = world.inner(k).lock().await;
    other(&s).map_or(Vec::new(), |(_, people)| people)
}

/// The group in two halves that do not hear each other, a call in each.
async fn two_calls(world: &World) -> (String, String) {
    for from in 0..4 {
        for to in (0..4).filter(|to| (from < 2) != (*to < 2)) {
            world.hold(Some(from), Some(to));
        }
    }
    for (starts, answers) in [(0, 1), (2, 3)] {
        world.call(starts).await.unwrap().unwrap();
        world
            .until("it rings", SOON, || async {
                world.rings(answers).await.is_some()
            })
            .await;
        world.answer(answers).await;
    }
    let calls = (world.together(&[0, 1]).await, world.together(&[2, 3]).await);
    assert_ne!(calls.0, calls.1);
    calls
}

/// The halves hear each other again: both calls go on, everybody is told of the other one, and goes
/// over with a press — the last one too, whose own call ends with that, and is not missed by anybody.
#[tokio::test]
async fn each_call_hears_of_the_other_and_whoever_likes_goes_over() {
    let world = world(4, None).await;
    let (first, second) = two_calls(&world).await;
    let name = |k: usize| world.mesh.nodes[k].name.clone();
    let group_id = world.mesh.g.group_id.clone();

    // One alone over there is ringing, for all we know: nothing to say of it.
    world.free(2, 0);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(told(&world, 0).await.is_empty());

    world.let_through();
    for (k, there) in [(0, [2, 3]), (1, [2, 3]), (2, [0, 1]), (3, [0, 1])] {
        let mut there = there.map(name);
        there.sort();
        world
            .until("told of the other call", SOON, || async {
                told(&world, k).await == there
            })
            .await;
    }
    assert_eq!(world.together(&[0, 1]).await, first);
    assert_eq!(world.together(&[2, 3]).await, second);

    // (A starter left alone while its call still rings goes over by itself: `group_redirect`. This
    // one's has rung out.)
    if let Some(call) = world.inner(0).lock().await.group_call.as_mut() {
        call.deadline.ring_expires_at = crate::now_secs() - 1;
    }
    super::group_end::mute_of(&*world.inner(1).lock().await)
        .unwrap()
        .set_user(true);
    switch(world.inner(1), &group_id).await.unwrap();
    assert_eq!(world.together(&[1, 2, 3]).await, second);
    let muted = |s: &crate::Session| super::group_end::mute_of(s).unwrap().user();
    assert!(muted(&*world.inner(1).lock().await), "muted, and heard");
    assert!(told(&world, 1).await.is_empty(), "one alone is left there");

    world
        .until("the last one there is told of all three", SOON, || async {
            told(&world, 0).await.len() == 3
        })
        .await;
    switch(world.inner(0), &group_id).await.unwrap();
    assert_eq!(world.together(&[0, 1, 2, 3]).await, second);
    assert!(switch(world.inner(0), &group_id).await.is_err());
    for k in 0..4 {
        assert!(told(&world, k).await.is_empty());
        let missed = |line: &String| line.contains("Missed");
        let lines = world.lines(k).await;
        // (Those who were busy were called, and did miss that call.)
        assert!(k < 2 || lines.iter().filter(|l| missed(l)).count() <= 1);
    }
}

/// Half the group was offline for as long as the first call rang, and never got a word of it: whoever
/// gets into their call hears from those in the first one that they are there, the member who
/// answered no less than the one who called.
#[tokio::test]
async fn a_call_that_came_later_hears_of_the_first() {
    let world = world(4, None).await;
    let (first, second) = two_calls(&world).await;
    for (from, to) in [(0, 2), (0, 3), (1, 2), (1, 3)] {
        world.lose(from, to);
    }
    world.let_through();
    let mut there = [0, 1].map(|k: usize| world.mesh.nodes[k].name.clone());
    there.sort();
    for k in [2, 3] {
        world
            .until("told of the first call", SOON, || async {
                told(&world, k).await == there
            })
            .await;
    }
    assert_eq!(world.together(&[0, 1]).await, first);
    assert_eq!(world.together(&[2, 3]).await, second);
}
