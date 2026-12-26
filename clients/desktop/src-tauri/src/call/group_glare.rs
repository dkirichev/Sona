//! Members starting a call of the same group at the same moment: one of the calls goes on, and
//! everybody ends up in it. Which one is [`client_core::groupglare`]'s to say — the same answer
//! on every device, without another message. What becomes of the calls on this device is here.
//!
//! A ring of a group's call that reaches a device already busy with *another* call of that group
//! is a **rival** ([`takes_in`]). It is neither shown nor refused: it is kept until one of the
//! two is out of the way.
//!
//! * **A starter** whose call loses while nobody else is in it gives it up ([`give_way`]) and
//!   answers the ring of the one that goes on: its user wants to be in a call of this group. The
//!   devices it rang are told where the call went (`moved_to`), so none of them records a missed
//!   one — and as they are offered a leg by everybody who gets into a call, one that was busy
//!   with the ring given up (an older version keeps only its first) is rung by that offer. If
//!   the call it gave its own up for is called off before it is in, it rings the group itself.
//! * **A starter** whose call goes on waits: the other gives way as soon as it has heard of
//!   this one, unless somebody is in the other call already — then its starter stays, and this
//!   one, alone, goes there. A call people talk in is given up for nobody; the other's starter is
//!   shown in (`group_redirect`).
//! * **A device being rung** by both shows the one that goes on. When the shown one is called off
//!   the other takes its place, in the same ring; the user sees one call.
//! * **A device that has answered** one of them, and is not in it with anybody yet when it is
//!   called off, answers the one it went to by itself ([`carry_on`]).
//!
//! Everything is decided from what is there at that moment, a few times a second while a rival is
//! kept ([`look`]), rather than by each of the dozen places that end a ring having to think of it.

use std::time::Duration;

use client_core::callstate::CallTerminalReason;
use client_core::groupglare::{decide, keeps_the_rule, Glare, OwnCall, Rank};
use tokio::time::Instant;

use super::switches::Mute;
use crate::*;

/// How often what is kept is looked at.
const LOOK: Duration = Duration::from_millis(150);
/// Rivals kept at once: a group has eight members in a call at most.
const KEPT: usize = 8;
/// How long the offer of the call ours was given up for may take to follow.
const FOLLOWS: Duration = Duration::from_secs(4);
/// How long the way into a call takes at most, up to its audio.
const WAY_IN: Duration = Duration::from_secs(30);
/// A rival's starter who is about to give way is not shown into the call it is coming to anyway.
const SHOW_IN_AFTER: Duration = Duration::from_secs(2);
/// What a start that gave way says to its caller: this device is on its way into another call.
pub(crate) const GAVE_WAY: &str = "the group's other call goes on";

/// What this device keeps of calls that cross (`Session::crossing`). Memory only: a ring carries
/// its room's key.
#[derive(Default)]
pub(crate) struct Crossing {
    rivals: Vec<Rival>,
    /// The group the call button is preparing a call of, nobody offered it yet.
    preparing: Option<String>,
    waiting: Option<Waiting>,
    /// The mute of a call just given up, for the way into the next one of that group.
    mute: Option<(String, Mute, Instant)>,
    watching: bool,
    /// The call this device answered into because our user had pressed call.
    pub(crate) pressed: Option<String>,
    /// Plays the version before the rule in tests.
    #[cfg(test)]
    pub(crate) unaware: bool,
}

struct Rival {
    ring: PendingGroupOffer,
    since: Instant,
}

/// Our user wants to be in a call of this group, and the one this device was getting into was
/// given up for another, whose offer is not here yet.
struct Waiting {
    group_id: String,
    group_name: String,
    ring_handle: String,
    moved_to: String,
    carried: Carried,
    until: Instant,
}

/// What goes along from one call to the other (`PendingGroupClaim::carried`).
#[derive(Clone, Default)]
pub(crate) struct Carried {
    /// The call's microphone mute, with the hold of another call on the audio.
    pub(crate) mute: Option<Mute>,
    /// The user pressed call: with nothing left to get into, the group is rung.
    pub(crate) started: bool,
}

impl Crossing {
    /// Whether this device is on its way into a call of `group_id` with nothing else to show
    /// for it.
    pub(crate) fn about(&self, group_id: &str) -> bool {
        self.preparing.as_deref() == Some(group_id)
            || self
                .waiting
                .as_ref()
                .is_some_and(|w| w.group_id == group_id)
    }

    /// The mute of what `ring` presents, if that is a call we wait for.
    pub(crate) fn waits_under(&self, ring: &str) -> Option<&Carried> {
        let waiting = self.waiting.as_ref().filter(|w| w.ring_handle == ring);
        waiting.map(|w| &w.carried)
    }

    /// The mute that goes along into the next call, while nothing else of this device's has it.
    pub(crate) fn mute_on_the_way(&self) -> Option<&Mute> {
        let waiting = self.waiting.as_ref().and_then(|w| w.carried.mute.as_ref());
        let kept = self.mute.as_ref();
        waiting.or(kept
            .filter(|(.., since)| since.elapsed() < WAY_IN)
            .map(|(_, mute, _)| mute))
    }

    /// The account's call is one we are waiting for.
    pub(crate) fn waits(&self) -> bool {
        self.waiting.is_some()
    }

    /// What the page is told of it: (group, its name).
    pub(crate) fn waits_for(&self) -> Option<(&str, &str)> {
        self.waiting
            .as_ref()
            .map(|w| (w.group_id.as_str(), w.group_name.as_str()))
    }

    /// Whoever `gone` says is no longer in `group_id` offers nothing for its calls; one that nobody
    /// is left in is not shown.
    pub(super) fn take_back(&mut self, group_id: &str, gone: impl Fn(&String) -> bool) {
        self.rivals.retain_mut(|r| {
            let theirs = |key: &String| r.ring.group_id == group_id && gone(key);
            r.ring.offers.retain(|key, _| !theirs(key));
            !r.ring.offers.is_empty()
        });
    }

    #[cfg(test)]
    pub(crate) fn rivals(&self) -> Vec<&str> {
        self.rivals
            .iter()
            .map(|r| r.ring.call_instance.as_str())
            .collect()
    }
}

// ── The order ──────────────────────────────────────────────────────────────────────────

fn rank_of(s: &Session, group_id: &str, by: &GroupCoordinator, call: &str, keeps: bool) -> Rank {
    let member = s
        .history
        .group(group_id)
        .and_then(|group| s.history.member_speaking(group, &by.identity_key))
        .map(|member| member.identity_key.clone());
    Rank {
        keeps_rule: keeps,
        account: member.unwrap_or_else(|| s.history.attribute_device(&by.identity_key)),
        device: by.identity_key.clone(),
        call_instance: call.into(),
    }
}

/// The place of the call `ring` is for; `None` until its starter's own offer is here, which says
/// whether that device keeps the rule.
fn rank(s: &Session, ring: &PendingGroupOffer) -> Option<Rank> {
    let caps = ring.peer_caps.get(&ring.coordinator.identity_key)?;
    let keeps = keeps_the_rule(&caps);
    Some(rank_of(
        s,
        &ring.group_id,
        &ring.coordinator,
        &ring.call_instance,
        keeps,
    ))
}

/// Somebody besides its starter is in the call `ring` is for.
fn joined(ring: &PendingGroupOffer) -> bool {
    ring.offers
        .keys()
        .any(|key| *key != ring.coordinator.identity_key)
}

/// Which of a group's rings comes first here: one somebody is in, then the rule's order.
fn place(s: &Session, ring: &PendingGroupOffer) -> (bool, bool, Option<Rank>) {
    let rank = rank(s, ring);
    (!joined(ring), rank.is_none(), rank)
}

/// `ring` can still be answered.
fn live(s: &Session, ring: &PendingGroupOffer) -> bool {
    let call = &ring.call_instance;
    ring.deadline.ring_expires_at > now_secs()
        && !ring.offers.is_empty()
        && !s.group_seen.is_over(call)
        && s.call_store.registry.terminal_reason(call).is_none()
}

/// The rival of `group_id` that comes first, by its index.
fn best(s: &Session, group_id: &str) -> Option<usize> {
    let rivals = s.crossing.rivals.iter().enumerate();
    rivals
        .filter(|(_, r)| r.ring.group_id == group_id && live(s, &r.ring))
        .min_by_key(|(_, r)| place(s, &r.ring))
        .map(|(at, _)| at)
}

// ── Rings coming in ────────────────────────────────────────────────────────────────────

/// A ring this device has nothing of yet, or not as its own: kept here if it crosses another
/// call of the group (`None`), else the offer handler's to ring or refuse.
pub(super) fn takes_in(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    ring: PendingGroupOffer,
) -> Option<PendingGroupOffer> {
    let group_id = ring.group_id.clone();
    if ring.offers.keys().any(|key| s.history.peer_blocked(key)) {
        return Some(ring);
    }
    #[cfg(test)]
    if s.crossing.unaware {
        return Some(ring);
    }
    let waited = |w: &mut Waiting| w.group_id == group_id;
    if let Some(waiting) = s.crossing.waiting.take_if(waited) {
        enter(inner, client, s, ring, waiting.ring_handle, waiting.carried);
        return None;
    }
    let known = |r: &&mut Rival| r.ring.call_instance == ring.call_instance;
    if let Some(known) = s.crossing.rivals.iter_mut().find(known) {
        for (key, caps) in ring
            .offers
            .keys()
            .filter_map(|key| Some((key, ring.peer_caps.get(key)?)))
        {
            known.ring.peer_caps.learn(key, &caps);
        }
        known.ring.offers.extend(ring.offers);
    } else {
        if !super::group_seen::busy_with(s, &group_id) || !crosses(s, &ring) {
            return Some(ring);
        }
        crate::diag!(
            "[group] another call of this group rings: {} is kept beside ours",
            short(&ring.call_instance)
        );
        if s.crossing.rivals.len() >= KEPT {
            s.crossing.rivals.remove(0);
        }
        s.crossing.rivals.push(Rival {
            ring,
            since: Instant::now(),
        });
    }
    show_first(inner, s, &group_id);
    watch(inner, client, s);
    None
}

/// Whether the rule has a say between `ring` and the call of its group this device is busy with.
/// Not when people talk in ours (the ringer is told busy, and shown in), nor between two calls
/// whose starters both do not know the rule.
fn crosses(s: &Session, ring: &PendingGroupOffer) -> bool {
    let group_id = &ring.group_id;
    let knows = |caps: Option<Vec<String>>| caps.is_none_or(|caps| keeps_the_rule(&caps));
    let theirs = knows(ring.peer_caps.get(&ring.coordinator.identity_key));
    if let Some(gc) = s.group_call.as_ref().filter(|g| g.group_id == *group_id) {
        return gc.connected.lock().unwrap().is_empty()
            && (theirs
                || super::auth::local_group_coordinator(s, &gc.coordinator)
                || knows(gc.peer_caps.get(&gc.coordinator.identity_key)));
    }
    let shown = s.group_incoming.as_ref();
    let shown = shown.or(s.group_claiming.as_ref().map(|claim| &claim.offer));
    match shown.filter(|o| o.group_id == *group_id) {
        Some(o) => theirs || knows(o.peer_caps.get(&o.coordinator.identity_key)),
        None => true, // ours, being prepared or started
    }
}

/// Rung by more than one: the one that comes first is the one shown.
fn show_first(inner: &Arc<Mutex<Session>>, s: &mut Session, group_id: &str) {
    let Some(at) = best(s, group_id) else {
        return;
    };
    let Some(shown) = s.group_incoming.as_ref().filter(|o| o.group_id == group_id) else {
        return;
    };
    // (Answered already, and waiting for the phone to be unlocked: it stays that call.)
    if answered_locked(s, &shown.call_instance) {
        return;
    }
    let rival = &s.crossing.rivals[at].ring;
    let decided = match (rank(s, rival), rank(s, shown)) {
        (Some(a), Some(b)) => a.decides(&b),
        _ => false,
    };
    if !decided || place(s, rival) >= place(s, shown) {
        return;
    }
    let rival = s.crossing.rivals.swap_remove(at).ring;
    let mut shown = s.group_incoming.take().expect("looked at above");
    // (Shown again, it takes over whatever is up then.)
    let next_handle = client_core::callstate::random_call_id();
    let handle = std::mem::replace(&mut shown.ring_handle, next_handle);
    s.crossing.rivals.push(Rival {
        ring: shown,
        since: Instant::now(),
    });
    show(inner, s, rival, handle);
}

/// The user answered `call_instance` over the lock screen, and has yet to unlock (`unlock`).
fn answered_locked(s: &Session, call_instance: &str) -> bool {
    s.pending_unlock
        .as_ref()
        .is_some_and(|pending| pending.call_instance_id == call_instance)
}

/// `ring` takes the place of the ring shown under `handle`: the phone rings on.
fn show(inner: &Arc<Mutex<Session>>, s: &mut Session, mut ring: PendingGroupOffer, handle: String) {
    crate::diag!(
        "[group] the ring is for call {} now",
        short(&ring.call_instance)
    );
    ring.ring_handle = handle;
    let (name, from) = (ring.group_name.clone(), ring.rang_by_username.clone());
    let (call, until) = (ring.call_instance.clone(), ring.deadline.ring_expires_at);
    s.group_incoming = Some(ring);
    super::ring_kept::started(s);
    eng().emit(
        "group_call",
        serde_json::json!({ "kind": "incoming", "name": name, "from": from }),
    );
    super::group_offer::spawn_ring_timeout(inner, call, until);
}

/// A member's leave: the rivals their offers were for hold them no longer.
pub(super) fn left(s: &mut Session, call_instance: &str, device: &str) {
    for rival in &mut s.crossing.rivals {
        if rival.ring.call_instance == call_instance {
            rival.ring.offers.remove(device);
        }
    }
}

// ── A ring, an answer or a start that is over ──────────────────────────────────────────

/// The ring shown is over without the user having touched it — called off (`moved_to`: the call
/// it was given up for), run out, or everybody in it gone. Another call of the group that rings
/// takes its place; one given up for a call whose offer is still on its way ends without a
/// word. Else it is the caller's to end as missed.
pub(super) fn ring_over(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    ring: PendingGroupOffer,
    moved_to: &str,
) -> Option<PendingGroupOffer> {
    if let Some(at) = best(s, &ring.group_id) {
        let next = s.crossing.rivals.swap_remove(at).ring;
        if answered_locked(s, &ring.call_instance) {
            // What waits for the unlock is for that very call, and ends with it.
            eng().cancel_ring(&ring.ring_handle, "");
            super::group_offer::start_ring(inner, s, next);
        } else {
            show(inner, s, next, ring.ring_handle);
        }
        return None;
    }
    if moved_to.is_empty() {
        return Some(ring);
    }
    crate::diag!(
        "[group] the ring's starter went to call {}",
        short(moved_to)
    );
    eng().cancel_ring(&ring.ring_handle, "");
    eng().emit(
        "group_call",
        serde_json::json!({ "kind": "missed", "quiet": true }),
    );
    None
}

/// The call this device was getting into is called off with nobody heard in it.
pub(super) struct Gone<'a> {
    pub(super) group_id: &'a str,
    pub(super) group_name: &'a str,
    pub(super) ring_handle: &'a str,
    /// The call it was given up for, if that is why.
    pub(super) moved_to: &'a str,
    pub(super) carried: Carried,
}

/// Go on into another call of the group: one that rings, the one `gone` went to, or — our user
/// had pressed call — a new one of ours. `false`: there is none, it ends here (its system call
/// included, which otherwise goes on as the next one's).
pub(super) fn carry_on(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    gone: Gone<'_>,
) -> bool {
    if !is_current(s, client) || s.account.is_none() {
        return false;
    }
    let handle = gone.ring_handle.to_string();
    if let Some(at) = best(s, gone.group_id) {
        let ring = s.crossing.rivals.swap_remove(at).ring;
        enter(inner, client, s, ring, handle, gone.carried);
        return true;
    }
    // (Over for everybody. One this device turned down or left before is one to go back to.)
    let ended = s.group_seen.is_over(gone.moved_to)
        || s.call_store.registry.terminal_reason(gone.moved_to)
            == Some(CallTerminalReason::CallerCancelled);
    if !gone.moved_to.is_empty() && !ended {
        joining(gone.group_id, gone.group_name);
        s.crossing.waiting = Some(Waiting {
            group_id: gone.group_id.into(),
            group_name: gone.group_name.into(),
            ring_handle: handle,
            moved_to: gone.moved_to.into(),
            carried: gone.carried,
            until: Instant::now() + FOLLOWS,
        });
        watch(inner, client, s);
        return true;
    }
    if !gone.carried.started {
        return false;
    }
    eng().end_system_call(&handle, telecom::cause::LOCAL);
    ring_the_group(inner, s, gone.group_id, gone.carried.mute);
    true
}

/// [`carry_on`] from an answer this device gave — waiting for its winner, or being joined.
pub(super) fn claim_over(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    claim: &PendingGroupClaim,
    moved_to: &str,
) -> bool {
    // (Its call may be half set up, on that mute.)
    let won = claim.won.as_ref().map(Mute::for_the_next_call);
    let gone = Gone {
        group_id: &claim.offer.group_id,
        group_name: &claim.offer.group_name,
        ring_handle: &claim.offer.ring_handle,
        moved_to,
        carried: Carried {
            mute: won.or_else(|| claim.carried.mute.clone()),
            started: claim.carried.started,
        },
    };
    carry_on(inner, client, s, gone)
}

/// The page is told that we are getting into a call of the group.
fn joining(group_id: &str, name: &str) {
    eng().emit(
        "group_call",
        serde_json::json!({ "kind": "outgoing", "group_id": group_id, "name": name, "rejoin": true }),
    );
}

/// Our user pressed call, and the call this device went to instead was called off: the group is
/// rung as the button would have.
fn ring_the_group(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    group_id: &str,
    mute: Option<Mute>,
) {
    crate::diag!("[group] the call we gave ours up for was called off: we ring the group");
    eng().emit("group_call", serde_json::json!({ "kind": "rejoin_over" }));
    let Some(slot) = CallSlot::reserve_locked(inner, s) else {
        eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
        return;
    };
    keep_mute(s, group_id, mute);
    let (inner, group_id) = (inner.clone(), group_id.to_string());
    eng().spawn(async move {
        let started = super::group::start_fresh_group_call(&inner, &group_id).await;
        // (Hung up on the way: whoever did has ended it.)
        if slot.release().await {
            ended_with(started);
        }
    });
}

/// The next call of `group_id` this device gets into by another way than answering a ring starts
/// with this mute.
pub(super) fn keep_mute(s: &mut Session, group_id: &str, mute: Option<Mute>) {
    s.crossing.mute = mute.map(|mute| (group_id.to_string(), mute, Instant::now()));
}

/// What [`keep_mute`] left for the call of `group_id` being set up now.
pub(super) fn take_mute(s: &mut Session, group_id: &str) -> Option<Mute> {
    let (group, mute, since) = s.crossing.mute.take()?;
    (group == group_id && since.elapsed() < WAY_IN).then_some(mute)
}

fn ended_with(way_in: Result<(), String>) {
    if let Err(error) = way_in {
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "ended", "error": super::relay_busy::in_words(error) }),
        );
    }
}

/// Answer `ring` for our user, who pressed Answer or call for another call of the group. The
/// system call `handle` goes on as this one's.
fn enter(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    mut ring: PendingGroupOffer,
    handle: String,
    carried: Carried,
) {
    crate::diag!("[group] getting into call {}", short(&ring.call_instance));
    joining(&ring.group_id, &ring.group_name);
    if !eng().system_calls().contains(&handle) {
        eng().start_system_call(&handle, &ring.group_name, false, false);
    }
    ring.ring_handle = handle.clone();
    let group_id = ring.group_id.clone();
    if let Err(error) = super::group::claim_ring(inner, client, s, ring, carried) {
        crate::diag!("[group] could not answer it: {error}");
        eng().end_system_call(&handle, telecom::cause::LOCAL);
        log_group_call_event(s, &group_id, "📞 Group call ended");
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "ended", "error": "Couldn't get into the call" }),
        );
    }
}

/// Our user is done with this group's call — turned it down, or hung up on the way in, here or
/// on another of our devices: the others that ring are not shown. They are given back, each
/// on record as over (`reason`), for the caller to say so where that is to be said.
pub(super) fn dismiss(
    s: &mut Session,
    group_id: &str,
    reason: CallTerminalReason,
) -> Vec<PendingGroupOffer> {
    let (theirs, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut s.crossing.rivals)
        .into_iter()
        .partition(|r| r.ring.group_id == group_id);
    s.crossing.rivals = rest;
    let rings: Vec<_> = theirs
        .into_iter()
        .map(|r| r.ring)
        .filter(|ring| live(s, ring))
        .collect();
    for ring in &rings {
        record_call_terminal(s, &ring.call_instance, &ring.ring_id, reason);
    }
    rings
}

/// The ring shown (its call and ring id), if `call_instance` is another call of the same group
/// that is kept beside it.
pub(super) fn shown_beside(s: &Session, call_instance: &str) -> Option<(String, String)> {
    let mut rivals = s.crossing.rivals.iter().map(|r| &r.ring);
    let kept = rivals.find(|ring| ring.call_instance == call_instance)?;
    let shown = s.group_incoming.as_ref();
    let shown = shown.filter(|shown| shown.group_id == kept.group_id)?;
    Some((shown.call_instance.clone(), shown.ring_id.clone()))
}

/// Hung up while waiting for a call's offer. Whether there was anything to end.
pub(super) fn hung_up(s: &mut Session) -> bool {
    let Some(waiting) = s.crossing.waiting.take() else {
        return false;
    };
    eng().end_system_call(&waiting.ring_handle, telecom::cause::LOCAL);
    log_group_call_event(s, &waiting.group_id, "📞 Group call ended");
    eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
    true
}

/// The vault locks, or the account goes: nothing is kept.
pub(crate) fn clear(s: &mut Session) {
    if let Some(waiting) = s.crossing.waiting.take() {
        eng().end_system_call(&waiting.ring_handle, telecom::cause::LOCAL);
    }
    let watching = s.crossing.watching;
    s.crossing = Crossing {
        watching, // the one that runs ends itself
        ..Default::default()
    };
}

// ── Our own call ───────────────────────────────────────────────────────────────────────

/// The button is preparing a call of `group_id` (`None`: not any more).
pub(super) fn prepares(s: &mut Session, group_id: Option<&str>) {
    s.crossing.preparing = group_id.map(str::to_string);
}

/// Somebody else's call of `group_id` rings, kept here.
pub(super) fn another_rings(s: &Session, group_id: &str) -> bool {
    best(s, group_id).is_some()
}

/// Until [`another_rings`] in `group_id`.
pub(super) async fn until_another_rings(inner: &Arc<Mutex<Session>>, group_id: &str) {
    while !another_rings(&*inner.lock().await, group_id) {
        tokio::time::sleep(LOOK).await;
    }
}

/// A call of ours that nobody was offered yet: a call of the group that rings goes first,
/// whatever the order. `true`: this device is on its way into that one.
pub(super) fn before_ours(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    group_id: &str,
) -> bool {
    let Some(at) = best(s, group_id) else {
        return false;
    };
    crate::diag!("[group] somebody started a call of this group just before us");
    let ring = s.crossing.rivals.swap_remove(at).ring;
    let carried = Carried {
        mute: take_mute(s, group_id),
        started: true,
    };
    let handle = client_core::callstate::random_call_id();
    enter(inner, client, s, ring, handle, carried);
    true
}

/// A member's answer has won, and they are on their way into our call: it is not empty, though
/// nothing of theirs is here yet.
fn somebody_answered(s: &Session, gc: &GroupCallCtl) -> bool {
    let members = s.history.group(&gc.group_id).map(|g| g.members.as_slice());
    members.unwrap_or_default().iter().any(|member| {
        let arbiter = gc.answer_arbiters.get(&member.identity_key);
        arbiter.is_some_and(|a| a.winner().is_some()) && !gc.departed.contains(&member.username)
    })
}

/// Give our own call — `call_instance`, its offers out, installed or not — up for a rival if the
/// rule says so. `true`: done, this device is on its way into that one.
pub(super) fn give_way(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    call_instance: &str,
) -> bool {
    // Rung out already, ours is a call nobody hears of any more: its order counts for nothing.
    let mut rung_out = false;
    let ours = if let Some(gc) = s
        .group_call
        .as_ref()
        .filter(|g| g.call_instance == call_instance && g.rejoin.is_none())
    {
        let ours = super::auth::local_group_coordinator(s, &gc.coordinator);
        if !ours || super::group_leave::others_in(&s.history, gc) || somebody_answered(s, gc) {
            return false;
        }
        rung_out = gc.deadline.ring_expires_at <= now_secs();
        (gc.group_id.clone(), gc.coordinator.clone())
    } else if let Some(start) = s
        .group_starting
        .as_ref()
        .filter(|start| start.call_instance == call_instance)
    {
        (start.group_id.clone(), start.coordinator.clone())
    } else {
        return false;
    };
    let (group_id, coordinator) = ours;
    let Some(at) = best(s, &group_id) else {
        return false;
    };
    let ring = &s.crossing.rivals[at].ring;
    let ours = rank_of(s, &group_id, &coordinator, call_instance, true);
    let theirs = rank(s, ring);
    let theirs_only = rung_out || joined(ring);
    if decide(OwnCall::Alone, &ours, theirs.as_ref(), theirs_only) != Glare::Join {
        return false;
    }
    let ring = s.crossing.rivals.swap_remove(at).ring;
    crate::diag!(
        "[group] two calls of this group at once: ours, {}, gives way to {}",
        short(call_instance),
        short(&ring.call_instance)
    );
    let Some((handle, mute)) =
        super::group_redirect::cancel_ours(client, s, call_instance, &ring.call_instance)
    else {
        return false;
    };
    let carried = Carried {
        mute: Some(mute),
        started: true,
    };
    enter(inner, client, s, ring, handle, carried);
    true
}

// ── Looking ────────────────────────────────────────────────────────────────────────────

fn watch(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session) {
    if std::mem::replace(&mut s.crossing.watching, true) {
        return;
    }
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move {
        loop {
            tokio::time::sleep(LOOK).await;
            let mut s = inner.lock().await;
            if !look(&inner, &client, &mut s) {
                s.crossing.watching = false;
                return;
            }
        }
    });
}

/// One look at everything kept. `false`: nothing is, any more.
fn look(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session) -> bool {
    if !is_current(s, client) || s.account.is_none() {
        clear(s);
        return false;
    }
    wait_on(inner, s);
    let rivals = std::mem::take(&mut s.crossing.rivals);
    let kept = rivals.into_iter().filter(|r| live(s, &r.ring)).collect();
    s.crossing.rivals = kept;
    let groups: std::collections::BTreeSet<String> = s
        .crossing
        .rivals
        .iter()
        .map(|r| r.ring.group_id.clone())
        .collect();
    for group_id in groups {
        step(inner, client, s, &group_id);
    }
    !s.crossing.rivals.is_empty() || s.crossing.waiting.is_some()
}

/// We wait for the offer of the call ours went to: it runs, by a member's word outside a ring
/// (then we get in as "Join call" does), or it never came.
fn wait_on(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    let Some(waiting) = s.crossing.waiting.as_ref() else {
        return;
    };
    let runs = s
        .group_seen
        .get(&waiting.group_id)
        .is_some_and(|seen| seen.call_instance == waiting.moved_to);
    if !runs && Instant::now() < waiting.until {
        return;
    }
    let waiting = s.crossing.waiting.take().expect("looked at above");
    eng().end_system_call(&waiting.ring_handle, telecom::cause::LOCAL);
    if runs {
        if let Some(slot) = CallSlot::reserve_locked(inner, s) {
            keep_mute(s, &waiting.group_id, waiting.carried.mute);
            let (inner, group_id) = (inner.clone(), waiting.group_id);
            eng().spawn(async move {
                let joined = super::group::group_call_start_inner(&inner, &group_id).await;
                if slot.release().await {
                    ended_with(joined);
                }
            });
            return;
        }
    } else if waiting.carried.started {
        ring_the_group(inner, s, &waiting.group_id, waiting.carried.mute);
        return;
    }
    log_group_call_event(s, &waiting.group_id, "📞 Group call ended");
    eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
}

/// What there is to do about the rivals of `group_id`, as this device stands.
fn step(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session, group_id: &str) {
    let of_group = |group: &str| group == group_id;
    if s.crossing.about(group_id)
        || s.group_starting
            .as_ref()
            .is_some_and(|g| of_group(&g.group_id))
        || s.group_claiming
            .as_ref()
            .is_some_and(|c| of_group(&c.offer.group_id))
    {
        return; // its own next step looks
    }
    // A ring for the very call this device got into by another way is answered.
    let own = s.group_call.as_ref().map(|gc| gc.call_instance.clone());
    s.crossing
        .rivals
        .retain(|r| Some(&r.ring.call_instance) != own.as_ref());
    if let Some(gc) = s.group_call.as_ref().filter(|g| of_group(&g.group_id)) {
        let call_instance = gc.call_instance.clone();
        if !gc.connected.lock().unwrap().is_empty() {
            show_in(inner, client, s, group_id);
        } else if !s.call_setup {
            // (The start holds the account's call slot until it has returned.)
            give_way(inner, client, s, &call_instance);
        }
        return;
    }
    if s.group_incoming
        .as_ref()
        .is_some_and(|o| of_group(&o.group_id))
    {
        show_first(inner, s, group_id);
        return;
    }
    // On the way into some call (this group's running one, perhaps): what of it is seen then.
    if s.call_setup {
        return;
    }
    // Nothing of ours in this group any more, and somebody still calls it: a ring like any other.
    if let Some(at) = best(s, group_id) {
        let ring = s.crossing.rivals.swap_remove(at).ring;
        super::group_offer::ring_or_busy(inner, client, s, ring);
    }
}

/// We talk in a call of the group while another rings: its starter comes into ours, if nobody
/// is in theirs (`group_redirect`). It is told once.
fn show_in(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session, group_id: &str) {
    let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut s.crossing.rivals)
        .into_iter()
        .partition(|r| r.ring.group_id == group_id && r.since.elapsed() >= SHOW_IN_AFTER);
    s.crossing.rivals = rest;
    for Rival { ring, .. } in due {
        let by = &ring.coordinator;
        let Some((username, _, _)) = ring.offers.get(&by.identity_key) else {
            continue;
        };
        super::group_redirect::redirect(
            inner,
            client,
            s,
            &super::group_redirect::Ring {
                group_id,
                call_instance: &ring.call_instance,
                sender_key: &by.identity_key,
                sender_device: &by.device_id,
                username,
                coordinator_key: &by.identity_key,
                coordinator_device: &by.device_id,
            },
        );
    }
}

fn short(call_instance: &str) -> String {
    call_instance.chars().take(8).collect()
}
