//! Whose device sent this to the group?
//!
//! A group event from a device that speaks for no member here waits (`client_core`'s
//! `history::held`). A member may have linked it since we last looked at them, and for somebody
//! who only reads nothing else ever looks. So it starts a look: every member of the group is
//! resolved, with the session lock released, and what turns out to come from a member's device
//! is applied and told about like any message that arrives.
//!
//! One look at a time in a session, with a pause between them that grows while they find
//! nothing; a member whose name cannot be asked for now leaves the whole look without an
//! answer, and it is made again.

use std::time::Duration;

use client_core::history::{GroupSetting, Look};
use client_core::Reuse;

use crate::*;

/// More names than this are asked for a little apart: the relay counts what one address asks.
const AT_ONCE: usize = 40;
const APART: Duration = Duration::from_millis(250);

/// Start looking, if something waits for it and nobody is.
pub(crate) fn kick(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, s: &mut Session) {
    if s.account.is_none() || s.group_look == Some(s.unlock_seq) || !is_current(s, client) {
        return;
    }
    if s.history.next_look().is_none() {
        return;
    }
    s.group_look = Some(s.unlock_seq);
    let (inner, client, unlock) = (inner.clone(), client.clone(), s.unlock_seq);
    eng().spawn(async move { run(&inner, &client, unlock).await });
}

async fn run(inner: &Arc<Mutex<Session>>, client: &Arc<Client>, unlock: u64) {
    loop {
        let look = {
            let mut s = inner.lock().await;
            // Another unlock has a task of its own.
            if s.group_look != Some(unlock) {
                return;
            }
            let look = holds(&s, client, unlock)
                .then(|| s.history.next_look())
                .flatten();
            let Some(look) = look else {
                s.group_look = None;
                return;
            };
            look
        };
        if !look.wait.is_zero() {
            tokio::select! {
                () = tokio::time::sleep(look.wait) => {}
                () = eng().network_back() => {}
            }
            // Something else may have settled it meanwhile, and the pause is over.
        }
        let answers = ask(client, inner, &look).await;
        let mut s = inner.lock().await;
        if holds(&s, client, unlock) {
            conclude(&mut s, &look, answers);
            crate::call::outcall::follow(inner, &mut s);
        }
    }
}

/// Is the session still the one the look was started in, over the same relay and route?
fn holds(s: &Session, client: &Arc<Client>, unlock: u64) -> bool {
    s.account.is_some() && s.unlock_seq == unlock && is_current(s, client) && !client.is_retired()
}

type Answers = Vec<(
    String,
    (
        client_core::multidevice::ResolvedDevices,
        client_core::multidevice::RosterUpdate,
    ),
)>;

/// Key transparency's answer for each name of `look`, a name it does not have left out; `None`
/// unless every one was answered. Whoever has another key now than they are known by here, and
/// handed it on themselves, is noted as who they are.
async fn ask(client: &Arc<Client>, inner: &Arc<Mutex<Session>>, look: &Look) -> Option<Answers> {
    let me = inner
        .lock()
        .await
        .account
        .as_ref()?
        .account_id()
        .to_string();
    let mut asked: Vec<&str> = look.names.iter().map(String::as_str).collect();
    asked.retain(|name| *name != me);
    // Ours too: the device may be one of our own.
    asked.push(&me);
    let mut answers = Vec::new();
    for some in asked.chunks(AT_ONCE) {
        if !answers.is_empty() {
            tokio::time::sleep(APART * AT_ONCE as u32).await;
        }
        answers.extend(client.look_up(some, Reuse::IfUnchanged).await.ok()?);
    }
    // A relay that no longer lets us in may say so by knowing nobody.
    if answers.iter().all(|(name, _)| *name != me) {
        return None;
    }
    let changed = inner.lock().await.history.changed_keys(look, &answers);
    for change in &changed {
        if client.handed_on(change, true).await.ok()? {
            let mut s = inner.lock().await;
            s.history.note_handed_on(&change.from, &change.to);
        }
    }
    Some(answers)
}

/// Take in what a look found, show what it released, and tell about it.
pub(crate) fn conclude(s: &mut Session, look: &Look, answers: Option<Answers>) {
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let me = me.unwrap_or_default();
    if let Some((_, (ours, update))) = answers.iter().flatten().find(|(name, _)| *name == me) {
        if s.history.apply_resolved(&me, ours, update).is_ok() {
            s.history.adopt_self(ours);
        }
    }
    let released = s
        .history
        .conclude_look(look, answers.as_deref(), now_secs());
    if answers.is_some() {
        let _ = s.persist();
    }
    show(s, &released);
}

/// These waited, and were just applied: show them, and tell about them.
pub(crate) fn show(s: &mut Session, released: &[InboundEvent]) {
    if released.is_empty() {
        return;
    }
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let me = me.unwrap_or_default();
    crate::diag!(
        "client: {} group event(s) shown: they came from a device a member linked since",
        released.len()
    );
    let mut plan = None;
    for event in released {
        timer_chip(&mut s.history, event);
        plan = notif_for_event(&s.history, event, &s.prefs.notif_level, &me).or(plan);
    }
    let _ = s.persist();
    eng().emit("sync", ());
    // One notification for all of them: they are shown at once.
    if let Some(plan) = plan {
        notify_now(&plan);
    }
}

/// A member changed a group's disappearing timer: say so in its thread. Not for a change that
/// waits, or that is nobody's, or that a later one replaces.
pub(crate) fn timer_chip(history: &mut History, event: &InboundEvent) {
    let InboundEvent::GroupTimerUpdate {
        sender_identity_key,
        group_id,
        disappearing_secs,
        at,
    } = event
    else {
        return;
    };
    let applied = history.group(group_id).is_some_and(|g| {
        // (Without a time: not if one set here replaces it, which nobody has been told of yet.)
        let stands = |at| g.stands(GroupSetting::Timer, at, sender_identity_key);
        at.is_none_or(stands)
            && g.disappearing_secs == *disappearing_secs
            && (history.is_own_device(sender_identity_key)
                || history.member_speaking(g, sender_identity_key).is_some())
    });
    if applied {
        let label = timer_label(*disappearing_secs);
        history.record_group_system(group_id, &label, now_secs());
    }
}
