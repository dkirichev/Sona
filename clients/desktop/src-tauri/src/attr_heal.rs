//! Attribution self-heal: inbound content from a device key we cannot attribute,
//! whose claimed username is a pinned contact or known group member, is quarantined
//! instead of silently dropped by the request gate's spoof
//! rule, then replayed after a KT-verified roster re-resolve. Split from runtime.rs; the delivery
//! loop quarantines through [`quarantine`] and spawns [`resolve_attr_and_replay`], and
//! `accept_key_change` drains the same quarantine after re-pinning a rotated key.
//!
//! What waits is part of the history (`client_core::history`, `waiting`): on the disk before it
//! is acknowledged, in the write that is made for the message anyway, and gone from there in the
//! one that has what became of it. So whoever takes something off the list puts it back or
//! applies it, and saves, in the same hold of the session.

use std::collections::HashSet;
use std::time::Duration;

use client_core::history::Waiting;
use client_core::multidevice::ResolvedDevices;
use client_core::Reuse;

use crate::*;

/// Quarantine `event` if it comes from a device key nothing attributes while claiming a
/// name we know (`History::device_resolution_candidate`): it may be a device the account
/// linked, its key rotated, or — for an account that never linked one — its KT binding we
/// have not resolved yet. `None`: not quarantined, handle it normally. `Some(resolve)`:
/// held; `resolve` names the account to re-resolve when none is in flight for it yet.
///
/// The name the device gives itself is noted first: it is what decides between two rosters
/// that both list it. One a roster lists that calls itself something nothing here connects
/// with it is held as well, once, until that name was looked up (`history::claims`).
///
/// A copy of what was done on another device of ours, from one not known to be ours, claims our
/// own name: it may have been linked since this device last had a reason to look at our roster.
/// So does its word that a call is over: a ring goes on until that is known to be ours.
pub(crate) fn quarantine(s: &mut Session, event: &InboundEvent) -> Option<Option<String>> {
    let device = event.sender_identity_key();
    // Behind what already waits from it.
    let waits = |s: &Session, name: &str| {
        let behind = s.history.waiting_for(name).any(|w| w.device() == device);
        behind.then(|| name.to_string())
    };
    let username = if event.is_own_copy() {
        let me = s.account.as_ref()?.account_id().to_string();
        let ask = s.history.may_be_ours(device).then(|| me.clone());
        // (What ends a ring is for now: from a device known to be ours it goes past the rest.)
        let copy = !event.is_call_signal();
        ask.or_else(|| waits(s, &me).filter(|_| copy))?
    } else {
        let (_, claimed) = event.attribution_claim()?;
        // In a group's calls a member may go by the name the group's list has for them
        // (`History::my_name_in_group`): that is no word on what they go by now.
        let by_the_list = matches!(event, InboundEvent::GroupCallOfferedV2 { .. });
        if !(by_the_list && s.history.listed_so(device, claimed)) {
            s.history.note_introduction(device, claimed);
        }
        s.history
            .device_resolution_candidate(device, claimed)
            .or_else(|| s.history.name_to_check(device, claimed))
            .or_else(|| s.history.key_to_ask_about(device, claimed))
            .or_else(|| waits(s, claimed))?
    };
    let change = matches!(
        event,
        InboundEvent::MessageEdited { .. }
            | InboundEvent::MessageDeleted { .. }
            | InboundEvent::ChatDeleted { .. }
            | InboundEvent::SelfChanged { .. }
    );
    if change && s.history.device_owner(device).is_none() {
        // Kept with the changes that came early as well (`history` `changes`): made as soon as
        // a roster says whose device it is, whoever asked for that. (One a roster lists already
        // may be somebody else's: what it changed is not to be looked for before that is known.)
        s.history.apply(event);
    }
    let mut event = event.clone();
    crate::stickers::take_in(s, &mut event);
    let gone = s.history.wait_for(&username, &event, now_secs());
    if gone > 0 {
        crate::diag!("client: too much waits for a name: {gone} event(s) given up for the latest");
    }
    Some(s.attr_inflight.insert(username.clone()).then_some(username))
}

/// Re-resolve `username`'s roster (KT-verified) and replay their quarantined events.
/// On success each event goes through the exact normal inbound treatment (apply →
/// visibility-gated notification → UI nudge). A device still absent from the verified
/// roster after the refresh is a real spoof: its events are dropped, loudly. A network
/// failure leaves everything where it waits — the next message from that sender, [`look_again`]
/// or an `accept_key_change` retries — but for what a device already
/// placed sent, which was only held to look its name up: that goes on as it is. So does what
/// waits for a name that the relay does not know, and nobody here any more (a request declined,
/// a contact deleted): it is a stranger's, as it would be if it came now.
///
/// The relay is asked with the session released, and what waits stays on its list until it
/// is applied, in one hold of the session: what comes meanwhile from the same device goes behind
/// it ([`quarantine`]), and a lock, or the end of the process, leaves it there for the next
/// unlock.
///
/// Returns whether the relay could be asked.
pub(crate) async fn resolve_attr_and_replay(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    username: &str,
) -> bool {
    loop {
        // The devices this is about. One that writes only from here on may have been linked
        // after the answer was given: it takes another look.
        let asked: HashSet<String> = {
            let mut s = inner.lock().await;
            let waiting = s.history.waiting_for(username);
            let devices: HashSet<_> = waiting.map(|w| w.device().to_string()).collect();
            if devices.is_empty() || !here(&s, client) {
                s.attr_inflight.remove(username);
                return true;
            }
            s.attr_inflight.insert(username.to_string());
            devices
        };
        let found = client.look_up(&[username], Reuse::IfUnchanged).await;
        let answered = !matches!(&found, Err(e) if e.will_pass());
        let (resolved, settle, parted) = {
            let mut s = inner.lock().await;
            if !here(&s, client) || s.history.waiting_for(username).next().is_none() {
                s.attr_inflight.remove(username);
                return answered; // (or applied by another look meanwhile)
            }
            let found = found.ok().and_then(|mut found| found.pop());
            let resolved = found.and_then(|(_, (resolved, update))| {
                let taken = s.history.apply_resolved(username, &resolved, &update);
                taken.ok().map(|()| resolved)
            });
            if let Some(us) = resolved.as_ref().filter(|r| is_us(&s, username, r)) {
                s.history.adopt_self(us);
            }
            if s.history.roster_disputed(username) {
                crate::diag!(
                    "client: {username}'s roster names a key another account has here; its devices are attributed to nobody"
                );
            }
            (
                resolved,
                s.history.names_to_settle(),
                s.history.parted_contact(username),
            )
        };
        // Whose the devices are may turn on names never looked up.
        let missed = learn(inner, client, &settle).await;
        if let Some(change) = &parted {
            learn_key_change(inner, client, change, true).await;
        }
        let (replay, late) = {
            let mut s = inner.lock().await;
            s.attr_inflight.remove(username);
            if !here(&s, client) {
                return answered;
            }
            let events = s.history.take_waiting(username);
            let found = resolved.is_some();
            let listed = |key: &str| {
                let devices = resolved.iter().flat_map(|r| &r.devices);
                devices.into_iter().any(|d| d.identity_key == key)
            };
            let (mut wait, mut asking, mut late) = (Vec::new(), Vec::new(), false);
            let mut go_on = Vec::new();
            for e in events {
                let key = e.device();
                let placed = s.history.device_owner(key).is_some();
                let new = found && !placed && !listed(key) && !asked.contains(key);
                late |= new;
                // Whether it is still them could not be asked: what they sent waits, for their
                // next message, the next connection or the next unlock.
                let open = s.history.key_to_ask_about(key, username).is_some();
                let known = || {
                    let candidate = s.history.device_resolution_candidate(key, username);
                    !answered || e.event().is_own_copy() || candidate.is_some()
                };
                if new || open {
                    asking.push(e);
                } else if !found && !placed && known() {
                    wait.push(e);
                } else {
                    go_on.push(e);
                }
            }
            if !found && !wait.is_empty() {
                crate::diag!(
                    "client: roster re-resolve for {username} failed; {} event(s) stay quarantined",
                    wait.len()
                );
            }
            wait_on(&mut s, username, asking, false);
            let given_up = wait_on(&mut s, username, wait, answered && missed.is_none());
            // (Nothing to write if the look changed nothing: it may be one of many.)
            let news = found || given_up || !go_on.is_empty();
            // One that could not be asked leaves that open: what turns on it goes on waiting.
            let resolved = resolved.as_ref().filter(|_| missed.is_none());
            let replay = replay_resolved(&mut s, username, go_on, resolved);
            if news {
                let _ = s.persist();
            }
            (replay, late)
        };
        finish_replay(inner, client, replay).await;
        if !late {
            return answered;
        }
    }
}

/// Another account comes, or none: what is being looked for was the old one's. (What waited went
/// with its history. Whatever runs for it stops with its unlock.)
pub(crate) fn forget(s: &mut Session) {
    s.unlock_seq = s.unlock_seq.wrapping_add(1);
    s.attr_inflight.clear();
    s.attr_looks += 1;
    s.group_look = None;
    s.group_list = None;
    s.owed = Default::default();
}

/// Is the vault open, over the relay `client` talks to?
fn here(s: &Session, client: &Arc<Client>) -> bool {
    s.account.is_some() && is_current(s, client)
}

/// Is `username`, found to be `resolved`, our own account? This device is one of its own then.
fn is_us(s: &Session, username: &str, resolved: &ResolvedDevices) -> bool {
    s.account.as_ref().is_some_and(|a| {
        let me = a.ratchet_ref().identity_key();
        a.account_id() == username && resolved.devices.iter().any(|d| d.identity_key == me)
    })
}

/// How long after a connection came up what waits is looked at, each time after the last: at
/// once, and twice more for what came in with it. (The relay is asked a lot as everybody comes
/// back, and may have refused.)
const LOOKS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(15),
    Duration::from_secs(60),
];
/// …and from then on, for as long as the connection holds: what came in the last hour each time,
/// all of it every hour.
const LATER: Duration = Duration::from_secs(300);
const HOURLY: usize = 12;

/// The connection is up again: look at what waits for a name that could not be asked about
/// while it was not, and go on looking for as long as something does. Nothing else would before
/// its sender writes again or the next unlock, and it is acknowledged already. One name after the
/// other; a newer connection takes over from an older one's.
pub(crate) fn look_again(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move {
        let mine = {
            let mut s = inner.lock().await;
            s.attr_looks += 1;
            s.attr_looks
        };
        for (wait, all) in rounds() {
            tokio::time::sleep(wait).await;
            let names: Vec<String> = {
                let s = inner.lock().await;
                if s.account.is_none() || !is_current(&s, &client) || s.attr_looks != mine {
                    return;
                }
                names_due(&s, all)
            };
            for name in names {
                if !resolve_attr_and_replay(&inner, &client, &name).await {
                    break; // the others could not be asked for either
                }
            }
        }
    });
}

/// The rounds of looks while a connection holds: how long after the last, and whether at
/// everything that waits.
pub(crate) fn rounds() -> impl Iterator<Item = (Duration, bool)> {
    let first = LOOKS.into_iter().map(|wait| (wait, true));
    first.chain((1..).map(|n: usize| (LATER, n.is_multiple_of(HOURLY))))
}

/// The names something waits for and nobody is asking about: all, or those with something that
/// came in the last hour.
pub(crate) fn names_due(s: &Session, all: bool) -> Vec<String> {
    let hour = LATER.as_secs() * HOURLY as u64;
    let recent = |w: &Waiting| now_secs().saturating_sub(w.since()) < hour;
    let mut names = s.history.names_waited_for();
    names.retain(|name| !s.attr_inflight.contains(name));
    names.retain(|name| all || s.history.waiting_for(name).any(recent));
    names
}

/// What a replay leaves to do once the session is released.
pub(crate) struct Replay {
    pub(crate) plans: Vec<NotifPlan>,
    pub(crate) call_signals: Vec<InboundEvent>,
    pub(crate) applied: bool,
}

/// Replay `username`'s quarantined `events` after a KT-verified resolve found `resolved`
/// (and `Client::resolve_account_devices` settled the local pin from it). An event whose
/// sender key is one of the verified devices of the name it claims goes on — a call
/// signal to the call handlers (which apply their own membership checks), content through
/// `History::apply` (whose request gate treats a stranger as a stranger). A key the
/// resolve did not verify, still unattributed, is a spoof: dropped. `resolved` is `None` if
/// the resolve failed (see [`resolve_attr_and_replay`]).
pub(crate) fn replay_resolved(
    s: &mut Session,
    username: &str,
    events: Vec<Waiting>,
    resolved: Option<&ResolvedDevices>,
) -> Replay {
    let mut replay = Replay {
        plans: Vec::new(),
        call_signals: Vec::new(),
        applied: false,
    };
    let me = s
        .account
        .as_ref()
        .map(|a| a.account_id().to_string())
        .unwrap_or_default();
    let level = s.prefs.notif_level.clone();
    // What waits on after all, in its order.
    let mut again = Vec::new();
    for waited in events {
        let mut event = waited.event();
        let key = waited.device().to_string();
        let claimed = event
            .attribution_claim()
            .map(|(_, username)| username)
            .unwrap_or_default();
        let lists = |r: &ResolvedDevices| r.devices.iter().any(|d| d.identity_key == key);
        let verified = claimed == username && resolved.is_some_and(lists);
        if verified
            && s.history.device_owner(&key).is_none()
            && s.history.device_unsettled(username, &key)
        {
            // Whose it is turns on a name that could not be asked for yet: it waits for that.
            again.push(waited);
            continue;
        }
        let own_copy = event.is_own_copy();
        let unknown = match own_copy {
            true => !s.history.is_own_device(&key),
            false => {
                let candidate = s.history.device_resolution_candidate(&key, claimed);
                !verified && candidate.is_some()
            }
        };
        if unknown {
            if resolved.is_none() {
                // Nothing was found out: it waits, behind what it follows.
                again.push(waited);
                continue;
            }
            if own_copy {
                s.history.note_not_ours(&key);
            }
            crate::diag!(
                "client: dropping quarantined event from {key}: not in {username}'s verified roster"
            );
            continue;
        }
        if s.history.peer_blocked(&key) {
            continue;
        }
        // A stranger's ring is a request, as in the delivery loop.
        if let InboundEvent::CallOfferedV2 { resume_of, .. } = &event {
            if resume_of.is_empty() && !s.history.screen_call_offer(&key, claimed, now_secs()) {
                replay.applied = true;
                let convo = s.history.attribute_device(&key);
                if s.history.request_needs_notify(&convo) {
                    let plan = request_notif_plan(&s.history, &convo, &level);
                    replay.plans.push(plan);
                }
                continue;
            }
        }
        if event.is_call_signal() {
            replay.call_signals.push(event);
            continue;
        }
        if let (Some(slot), Some(sticker)) = (event.sticker_mut(), waited.sticker()) {
            // (With its picture gone it is the words that stand for it.)
            s.open_stickers();
            *slot = s.stickers.picture_of(sticker).map(Arc::unwrap_or_clone);
        }
        s.history.apply(&event);
        crate::receive::own_timer_chip(&mut s.history, &event);
        replay.applied = true;
        let convo = s.history.attribute_device(&key);
        let plan = if s.history.request_pending_for_key(&convo) {
            s.history
                .request_needs_notify(&convo)
                .then(|| request_notif_plan(&s.history, &convo, &level))
        } else {
            let visible = match &event {
                InboundEvent::Message { msg_id, .. } | InboundEvent::Attachment { msg_id, .. } => {
                    s.history.message(&convo, msg_id).is_some()
                }
                _ => true,
            };
            visible
                .then(|| notif_for_event(&s.history, &event, &level, &me))
                .flatten()
        };
        replay.plans.extend(plan);
    }
    wait_on(s, username, again, resolved.is_some());
    replay
}

/// These, taken off the list, wait on for `username`: a look left it open whose they are
/// (`answered`: with everything answered that it asked). Whether any was given up instead.
fn wait_on(s: &mut Session, username: &str, events: Vec<Waiting>, answered: bool) -> bool {
    let given_up = s.history.wait_on(events, answered, now_secs());
    if given_up > 0 {
        crate::diag!("client: {given_up} event(s) waited for {username} in vain: given up");
    }
    given_up > 0
}

/// The rest of a replay, the session released: the page told, notifications posted, call
/// signals handled.
pub(crate) async fn finish_replay(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    replay: Replay,
) {
    if replay.applied {
        eng().emit("sync", ());
    }
    for plan in &replay.plans {
        notify_now(plan);
    }
    let (names, groups) = {
        let mut s = inner.lock().await;
        // (What another device of ours has set, or asks, may have waited too.)
        cmd::own::follow(inner, &mut s, false);
        (s.history.names_to_remember(), s.history.groups_with_news())
    };
    for group in groups {
        cmd::queue::kick(inner, &group, true);
    }
    file_renamed(inner, client, names);
    for event in replay.call_signals {
        handle_call_signal(inner, client, event).await;
    }
}

/// At the unlock: ask key transparency about the names that alone keep a pinned roster from
/// being believed (`History::names_to_settle`: none, as a rule — a contact renamed since, or
/// not resolved for long), look at what still waits for a name, look up the names contacts go
/// by now ([`file_renamed`]), and see to what waits in groups (`group_look`). The lock is taken
/// only around the local steps.
pub(crate) async fn settle_names(inner: &Arc<Mutex<Session>>, client: &Arc<Client>) {
    let names = {
        let mut s = inner.lock().await;
        if s.account.is_none() || !is_current(&s, client) {
            return;
        }
        s.history.names_to_settle()
    };
    learn(inner, client, &names).await;
    // What came meanwhile and waited for the answer, or was waiting for one when the app
    // locked or ended.
    let waiting = inner.lock().await.history.names_waited_for();
    for name in waiting {
        if !resolve_attr_and_replay(inner, client, &name).await {
            break; // the others could not be asked for either: at the next connection
        }
    }
    let names = inner.lock().await.history.names_to_remember();
    ask_names(inner, client, names).await;
    crate::group_list::tell_admins(inner, client).await;
    let mut s = inner.lock().await;
    crate::group_look::kick(inner, client, &mut s);
    crate::group_list::kick(inner, client, &mut s);
}

/// Contacts, or members of our groups, said, or wrote under, `names`, which they are not known by
/// (`History::names_to_remember`): look them up, and file each under the name that is theirs.
/// Not waited for.
pub(crate) fn file_renamed(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let (inner, client) = (inner.clone(), client.clone());
    eng().spawn(async move { ask_names(&inner, &client, names).await });
}

async fn ask_names(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, names: Vec<String>) {
    for name in &names {
        let found = client.look_up_name(name).await;
        let mut s = inner.lock().await;
        if s.account.is_none() || !is_current(&s, client) {
            return;
        }
        // (A call that began meanwhile keeps the names it began with.)
        crate::group_list::follow_calls(&mut s);
        match found {
            Ok(Some(resolved)) => {
                let filed = s.history.remember_name(name, &resolved);
                let _ = s.persist();
                if filed {
                    refresh_call_screen(&mut s);
                    eng().emit("sync", ());
                    crate::group_list::kick(inner, client, &mut s);
                }
            }
            // Not an answer: the next message of theirs, or the next unlock, asks again.
            Err(e) if e.will_pass() => s.history.ask_again(&names),
            // A name they gave up: an old message of theirs came late, or a group lists them so.
            Ok(None) => s.history.note_name_given_up(name, None),
            Err(_) => {} // nobody's
        }
    }
}

/// Resolve each of `names`, with the lock released, and keep what key transparency says of
/// it. Returns the last error that asking again may cure, if any.
async fn learn(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    names: &[String],
) -> Option<String> {
    let mut missed = None;
    for name in names {
        let (resolved, update) = match client.fetch_account_devices(name).await {
            Ok(found) => found,
            Err(e) => {
                missed = e.will_pass().then(|| e.to_string()).or(missed);
                continue;
            }
        };
        let mut s = inner.lock().await;
        if s.account.is_none() || !is_current(&s, client) {
            return missed;
        }
        if s.history.apply_resolved(name, &resolved, &update).is_ok() {
            let _ = s.persist();
        }
    }
    if missed.is_some() {
        inner.lock().await.history.ask_again(names);
    }
    missed
}

/// A contact's name has another key now than they are known by here: ask whether they handed it
/// on themselves (their account moved to another of their devices). Then what they write is
/// theirs also before the user has accepted the change.
pub(crate) async fn learn_key_change(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    change: &client_core::history::KeyChange,
    patient: bool,
) {
    // (Not if the relay could not be asked: the question stays open.)
    if let Ok(theirs) = client.handed_on(change, patient).await {
        let mut s = inner.lock().await;
        if s.account.is_none() || !is_current(&s, client) {
            return;
        }
        if theirs {
            s.history.note_handed_on(&change.from, &change.to);
            let _ = s.persist();
        } else {
            s.history.note_not_handed_on(change);
        }
    }
}

/// Before `username` becomes a contact under `key`: refuse if that key is another contact's,
/// and key transparency pairs it with another signing key for them than for `username`: it goes
/// with only one of the two. A contact found again under a new name has the same pair under
/// both. Asks the relay only when another contact has the key, and fails if it cannot be asked
/// then.
pub(crate) async fn key_is_free(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    username: &str,
    key: &str,
) -> Result<(), String> {
    let mut names = inner.lock().await.history.contacts_sharing(username, key);
    if names.is_empty() {
        return Ok(());
    }
    names.insert(0, username.to_string());
    let missed = learn(inner, client, &names).await;
    match inner.lock().await.history.borrowed_key(username, key) {
        None => missed.map_or(Ok(()), Err),
        Some(other) => {
            crate::diag!("client: {username} has the key of the contact {other}: not added");
            Err(format!(
                "“{username}” can't be added: you have them under the name “{other}” already, or one \
                 of the two is a mistake. Ask {other}, in person or on a call, which username is \
                 theirs"
            ))
        }
    }
}

/// [`key_is_free`] for the key `username` is published with now: a contact not known yet, or
/// one whose changed key is being accepted. That key, if it is free. Fails if the relay cannot
/// be asked; a name it does not know is left to the command to report.
pub(crate) async fn published_key_is_free(
    inner: &Arc<Mutex<Session>>,
    username: &str,
) -> Result<Option<String>, String> {
    let Some(client) = inner.lock().await.client.clone() else {
        return Ok(None);
    };
    match client.fetch_account_devices(username).await {
        Ok((resolved, _)) => {
            key_is_free(inner, &client, username, &resolved.primary_key).await?;
            Ok(Some(resolved.primary_key))
        }
        Err(e) if e.will_pass() => Err(e.to_string()),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
#[path = "attr_kept_tests.rs"]
mod kept_tests;
