//! What comes in on a delivery socket: opened and applied with the session held, a batch at a
//! time; on the disk, then acknowledged, with the session let go of.
//!
//! **Nothing is acknowledged before it is on the disk.** Opening a message spends its keys, so
//! from then on this device has the only copy there is: the relay deletes its own at the
//! acknowledgement. A kill before the state is written has the relay hand the message out again
//! to a session that can still open it; a kill after that, and before the acknowledgement, to a
//! history that knows it was opened (`History::has_opened`). Nothing is lost, and nothing is
//! there twice.
//!
//! **What has arrived by the time the session is free is taken together** ([`take`]), saved in
//! one write and then acknowledged, instead of a write for each. A call's signal ends a batch,
//! so that it is handled at its place among the messages, and at once.
//!
//! **What nobody waits for is saved with the next thing that is**: a typing signal, a tick. It
//! shows at once, and stays unacknowledged until then ([`Unacked`]) — for [`WITHIN`] at most.

use std::collections::VecDeque;
use std::time::Duration;

use crate::news::News;
use crate::saving::Change;
use crate::*;

/// At most this much is taken in one hold of the session.
pub(crate) const BATCH: usize = 32;
/// How long what nobody waits for may go unsaved.
pub(crate) const WITHIN: Duration = Duration::from_secs(1);
/// The disk would not take a state: tried again this much later.
const AGAIN: Duration = Duration::from_secs(5);

/// What one frame leaves to do once the session is let go of.
#[derive(Default)]
pub(crate) struct After {
    /// Call signaling may need the network and its own session mutations.
    pub(crate) call_signal: Option<InboundEvent>,
    pub(crate) notif: Option<NotifPlan>,
    /// Who is typing, or no longer is, for the page.
    pub(crate) typing: Option<crate::typing::Typing>,
    /// A linked device's history re-export request (primary only): surface it to
    /// the UI so the user can approve it with their password. The last: it takes parts.
    pub(crate) resync: Option<(String, String, String, bool)>,
    /// A device linked here is to be given (more of) its chats (`cmd::handover`).
    pub(crate) handover: bool,
    /// Whose list of devices is an older one here than they have now (`cmd::lists`).
    pub(crate) older_list: Option<String>,
    /// A primary-ownership transfer offered to this device: surface to the UI
    /// for the password-gated accept.
    pub(crate) promotion_offered: bool,
    /// A username whose roster needs a KT re-resolve (attribution quarantine).
    pub(crate) attr_resolve: Option<String>,
}

/// The relay ended the connection with a claim about this mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    AuthFailed,
    /// Server-asserted: to be verified, never acted on from the frame alone.
    Revoked,
}

/// A batch, opened and applied.
#[derive(Default)]
pub(crate) struct Taken {
    /// To be acknowledged once `change` is on the disk.
    pub(crate) acks: Vec<String>,
    pub(crate) change: Option<Change>,
    /// There is something in it that is not to wait for another write to come along.
    pub(crate) at_once: bool,
    /// "Delivered" receipts, each in its place, to be posted once `change` is on the disk…
    pub(crate) receipts: Vec<client_core::Placed>,
    /// Messages of ours that have reached somebody: our other devices do not know yet.
    arrived_there: Vec<client_core::history::Delivered>,
    /// …and something was queued that a drain is to post then.
    pub(crate) queued: bool,
    /// The conversations something is owed in to a device that was heard from (`cmd::owed`).
    pub(crate) owed: Vec<(String, bool)>,
    /// …and whether there are changes such a device was not told of (`cmd::changes`).
    pub(crate) untold: bool,
    /// Names contacts go by now: looked up before they are filed under them.
    pub(crate) new_names: Vec<String>,
    /// Something was applied…
    pub(crate) news: bool,
    /// …and this of it is new to the page.
    pub(crate) shows: News,
    /// What had waited at the relay is in (its `ready`).
    pub(crate) caught_up: bool,
    /// A real message frame arrived that we could not decrypt (desynced ratchet).
    pub(crate) undecryptable: bool,
    /// Those frames' ids.
    pub(crate) unopened: Vec<String>,
    pub(crate) after: Vec<After>,
    pub(crate) end: Option<End>,
}

/// Messages that arrived, by the device they are from: its account's name, its key, their ids.
type Arrived = Vec<(String, String, Vec<String>)>;

/// Open and apply what of `frames` goes together, oldest first; the rest stays in there. `None`:
/// the vault is locked.
pub(crate) fn take(
    s: &mut Session,
    client: &Arc<Client>,
    frames: &mut VecDeque<String>,
) -> Option<Taken> {
    let mut taken = Taken::default();
    let mut arrived = Arrived::new();
    crate::group_list::follow_calls(s);
    while let Some(text) = frames.pop_front() {
        match client_core::decode_frame(&text, s.account.as_mut()?) {
            client_core::Decoded::Event {
                mut event,
                ack_msg_id,
            } => {
                s.history.note_opened(&ack_msg_id);
                s.history.note_upto(&mut event);
                taken.acks.push(ack_msg_id);
                taken.at_once |= !may_wait(&event);
                let after = opened(s, client, event, &mut taken, &mut arrived);
                let last = after.call_signal.is_some();
                taken.after.push(after);
                if last {
                    break;
                }
            }
            // Permanently undecryptable: ack it out of the mailbox so it
            // cannot poison delivery.
            client_core::Decoded::Ignore {
                ack_msg_id,
                dropped,
            } => {
                // Never drop it SILENTLY: see `opened::warn_of_dropped`.
                let warn = crate::opened::warn_of_dropped(
                    &s.history,
                    ack_msg_id.as_deref(),
                    dropped.as_ref(),
                );
                taken.undecryptable |= warn;
                taken.at_once |= warn;
                taken.unopened.extend(ack_msg_id.clone().filter(|_| warn));
                taken.acks.extend(ack_msg_id);
            }
            client_core::Decoded::Ready => taken.caught_up = true,
            client_core::Decoded::AuthFailed => taken.end = Some(End::AuthFailed),
            client_core::Decoded::Revoked => taken.end = Some(End::Revoked),
        }
        if taken.end.is_some() {
            break;
        }
    }
    acknowledge_to_senders(s, client, arrived, &mut taken);
    for placed in cmd::own::tell_of_arrivals(s, client, std::mem::take(&mut taken.arrived_there)) {
        taken.queued |= placed.queued;
        taken.receipts.push(placed);
    }
    // (Read on another device by the time this one has it: there is nothing to say.)
    for after in &mut taken.after {
        let read = |n: &mut NotifPlan| s.history.read_before_it_came(&n.chat_key, &n.msg_id);
        after.notif.take_if(read);
    }
    if taken.news {
        taken.new_names = s.history.names_to_remember();
        // Somebody was let into a group who is to hear from us of what was changed here.
        let groups = s.history.groups_with_news();
        taken.owed.extend(groups.into_iter().map(|g| (g, true)));
    }
    // (Also of what did not open: what was known to have been opened may not be saved yet.)
    if !taken.receipts.is_empty() || taken.queued {
        taken.change = Some(s.change());
    } else if !taken.acks.is_empty() {
        taken.change = Some(s.change_for_later());
    }
    if taken.after.iter().any(|a| a.call_signal.is_some()) {
        s.no_pause(); // somebody waits for it with the phone in their hand
    }
    Some(taken)
}

/// Does nobody have to hear that this is on the disk — not its sender, not the user? (It shows
/// at once all the same.)
fn may_wait(event: &InboundEvent) -> bool {
    matches!(
        event,
        InboundEvent::Typing { .. }
            | InboundEvent::GroupTyping { .. }
            | InboundEvent::Receipt { .. }
            | InboundEvent::SelfReadSeen { .. }
            | InboundEvent::PeerHead { .. }
    )
}

/// Apply one event.
fn opened(
    s: &mut Session,
    client: &Arc<Client>,
    mut event: InboundEvent,
    taken: &mut Taken,
    arrived: &mut Arrived,
) -> After {
    let mut after = After::default();
    // Blocked peer: drop silently (no record, no receipt) but ack
    // so the relay doesn't keep redelivering it.
    if s.history.key_blocked(event.sender_identity_key()) {
        return after;
    }
    // Attribution self-heal: an event from an unattributed
    // device key claiming a name we know is quarantined and
    // the claimed account re-resolved (KT-verified); replay
    // happens on success. The frame is acked — we own
    // delivery of the quarantined copy now (`attr_heal`).
    if let Some(resolve) = crate::attr_heal::quarantine(s, &event) {
        after.attr_resolve = resolve;
        return after;
    }
    // Another device of a blocked peer's.
    if s.history.peer_blocked(event.sender_identity_key()) {
        return after;
    }
    crate::stickers::take_in(s, &mut event);
    // Message-request gate for rings: a fresh 1:1 offer
    // from a stranger/pending sender must never reach the
    // call pipeline — it folds into their request instead.
    // Reconnect offers pass (they only ever resume a call
    // this device is already in), and answers/hangups only
    // touch existing call state.
    let ring_ok = match &event {
        InboundEvent::CallOfferedV2 {
            sender_identity_key,
            sender_username,
            resume_of,
            ..
        } if resume_of.is_empty() => {
            s.history
                .screen_call_offer(sender_identity_key, sender_username, now_secs())
        }
        _ => true,
    };
    if ring_ok && event.is_call_signal() {
        after.call_signal = Some(event.clone());
    }
    if let InboundEvent::SyncRequested {
        sender_identity_key,
        provisioning_id,
        link_secret_b64,
    } = &event
    {
        if s.history.is_own_device(sender_identity_key) {
            after.resync = Some((
                sender_identity_key.clone(),
                provisioning_id.clone(),
                link_secret_b64.clone(),
                false,
            ));
        }
    }
    after.handover = s
        .history
        .heard_from_linked(event.sender_identity_key(), now_secs());
    if let InboundEvent::HandoverAsked {
        sender_identity_key,
        provisioning_id,
        link_secret_b64,
        shown,
        since,
    } = &event
    {
        // It shows that it has the key it got when it was linked, with the password then: it is
        // given what it had. Any other device of ours takes the password.
        let device = sender_identity_key;
        if s.history
            .grant_handover(device, link_secret_b64, shown, *since)
        {
            after.handover = true;
        } else if since.is_none()
            && s.history.is_primary_device()
            && s.history.is_own_device(device)
        {
            // (One that asks by itself for what is new is no reason to ask a person.)
            after.resync = Some((
                device.clone(),
                provisioning_id.clone(),
                link_secret_b64.clone(),
                true,
            ));
        }
    }
    // A primary-transfer offer is honored only on a linked
    // device and only from the ratchet-authenticated key we
    // know as our account's current primary.
    if let InboundEvent::PrimaryTransferOffered {
        sender_identity_key,
        entry,
        demoted,
    } = &event
    {
        if !s.history.is_primary_device()
            && s.history.self_primary_key() == Some(sender_identity_key.as_str())
        {
            // Persisted (sealed) with history: if the accept
            // later dies between publishing the rotation and
            // the roster, this survives the restart and the
            // retry completes the transfer — the old primary
            // can no longer re-send it.
            s.history
                .set_pending_promotion(entry.clone(), demoted.clone());
            after.promotion_offered = true;
        }
    }
    taken.shows.add(News::from_event(&s.history, &event));
    let there = s.history.first_heard_arrived(&event);
    taken.arrived_there.extend(there);
    // Poison-DoS insurance: no panic is reachable in `apply`
    // today, but a crafted event must never crash the delivery
    // loop for good. Catch and continue — the event is still
    // acked below, so it isn't redelivered and re-panicked.
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.history.apply(&event))).is_err() {
        crate::diag!("client: history.apply panicked on an inbound event; dropping it");
    }
    cmd::own::read_elsewhere(s, &event);
    if let InboundEvent::DevicesChanged {
        sender_identity_key,
        seq,
    } = &event
    {
        let theirs = s.history.older_list_of(sender_identity_key, *seq);
        after.older_list = theirs.map(str::to_string);
    }
    let me = s
        .account
        .as_ref()
        .map(|a| a.account_id().to_string())
        .unwrap_or_default();
    // Pending sender: normal notifications stay silent —
    // ONE "message request" notification per request
    // lifecycle instead (the history latch is one-shot).
    let sender_convo = s.history.attribute_device(event.sender_identity_key());
    after.notif = if s.history.request_pending_for_key(&sender_convo) {
        s.history
            .request_needs_notify(&sender_convo)
            .then(|| request_notif_plan(&s.history, &sender_convo, &s.prefs.notif_level))
    } else {
        // Notify only what the timeline actually shows —
        // apply() may have dropped the event (spoof rule); a
        // content notification for an invisible message is a
        // lie (same gating the delivery receipt gets below).
        let visible = match &event {
            InboundEvent::Message { msg_id, .. } | InboundEvent::Attachment { msg_id, .. } => {
                s.history.message(&sender_convo, msg_id).is_some()
            }
            _ => true,
        };
        if visible {
            notif_for_event(&s.history, &event, &s.prefs.notif_level, &me)
        } else {
            crate::diag!("client: inbound message dropped by apply(); notification suppressed");
            None
        }
    };
    // Ephemeral, never persisted: the open thread updates live.
    after.typing = crate::typing::told_by(&s.history, &event);
    match &event {
        // The peer changed the disappearing timer — drop a local
        // system chip so the change is visible in the transcript.
        InboundEvent::TimerUpdate {
            sender_identity_key,
            disappearing_secs,
            ..
        } => {
            let peer = s.history.attribute_device(sender_identity_key);
            // (Not of somebody who only asks to write, who sets none, nor of one that came after
            // a later one.)
            if !s.history.control_gated(&peer) && s.history.timer(&peer) == *disappearing_secs {
                let label = timer_label(*disappearing_secs);
                s.history.record_system(&peer, &label, now_secs());
            }
        }
        InboundEvent::SelfTimerUpdate { .. } => own_timer_chip(&mut s.history, &event),
        // A member changed a group's timer — chip in the group
        // thread (not if it waits: `group_look`).
        InboundEvent::GroupTimerUpdate { .. } => {
            crate::group_look::timer_chip(&mut s.history, &event);
        }
        // (Kick/re-add detection lives in History::apply — the
        // self primary key is seeded at unlock even for
        // single-device accounts, so no backstop is needed.)
        _ => {}
    }
    // "Delivered" receipt for anything with timeline presence —
    // texts and attachments alike.
    if let InboundEvent::Message {
        sender_identity_key: key,
        sender_username: username,
        msg_id,
        ..
    }
    | InboundEvent::Attachment {
        sender_identity_key: key,
        sender_username: username,
        msg_id,
        ..
    } = &event
    {
        // Only receipt what actually landed in the timeline:
        // a message the request gate withheld (or that is
        // held behind a pending request) must not leak a
        // "delivered" signal back to its sender.
        let convo = s.history.attribute_device(key);
        let recorded = s.history.message(&convo, msg_id).is_some();
        if recorded && !username.is_empty() && !s.history.request_pending_for_key(&convo) {
            match arrived
                .iter_mut()
                .find(|(u, k, _)| u == username && k == key)
            {
                Some((_, _, ids)) => ids.push(msg_id.clone()),
                None => arrived.push((username.clone(), key.clone(), vec![msg_id.clone()])),
            }
        }
    }
    // Multi-device primary: forward a legacy sender's message
    // to our linked devices (no-network sync path; only devices
    // we already share a session with — see the link-time hello).
    if s.multi_device && s.history.is_primary_device() {
        let sess = &mut *s;
        if let Some(account) = sess.account.as_mut() {
            // Durable: a crash/kill between ack and post must
            // not lose the linked devices' copy for good.
            let forward = client.forward_inbound(account, &mut sess.history, &event);
            taken.queued |= forward.unwrap_or(true);
        }
    }
    taken
        .owed
        .extend(cmd::owed::heard_from(s, event.sender_identity_key()));
    taken.untold |= s.owed.changes;
    taken.news = true;
    after
}

/// WE changed the timer on another of our own devices — same chip here (the timer itself was
/// adopted by `History::apply`, gated on a verified own device).
pub(crate) fn own_timer_chip(history: &mut History, event: &InboundEvent) {
    let InboundEvent::SelfTimerUpdate {
        sender_identity_key,
        peer_key,
        disappearing_secs,
        ..
    } = event
    else {
        return;
    };
    // (Not of one that came after a later one.)
    let stands = history.timer(peer_key) == *disappearing_secs;
    if stands && history.is_own_device(sender_identity_key) {
        let label = timer_label(*disappearing_secs);
        history.record_system(peer_key, &label, now_secs());
    }
}

/// Tell the senders that their messages are here: one receipt to a device for all it sent.
fn acknowledge_to_senders(
    s: &mut Session,
    client: &Arc<Client>,
    arrived: Arrived,
    taken: &mut Taken,
) {
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return;
    };
    for (username, key, ids) in arrived {
        // To the DEVICE that sent this, not the account mailbox; behind a message of ours still
        // on its way to that device, and before the next.
        if let Ok(placed) = client.place_delivered(account, &mut sess.history, &username, &key, ids)
        {
            taken.queued |= placed.queued;
            taken.receipts.push(placed);
        }
    }
}

/// Taken, and not acknowledged yet — nor answered: it waits for a state that has it to be on the
/// disk.
pub(crate) struct Unacked {
    ids: Vec<String>,
    /// The "delivered" receipts for it.
    receipts: Vec<client_core::Placed>,
    change: Option<Change>,
    /// When that state is written if nothing else came along to write it for.
    pub(crate) by: tokio::time::Instant,
}

impl Unacked {
    pub(crate) fn new() -> Self {
        Self {
            ids: Vec::new(),
            receipts: Vec::new(),
            change: None,
            by: tokio::time::Instant::now(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(crate) fn overdue(&self) -> bool {
        !self.is_empty() && self.by <= tokio::time::Instant::now()
    }

    /// A batch was taken.
    pub(crate) fn add(&mut self, taken: &mut Taken) {
        if self.is_empty() {
            self.by = tokio::time::Instant::now() + WITHIN;
        }
        self.ids.append(&mut taken.acks);
        self.receipts.append(&mut taken.receipts);
        self.change = taken.change.take().or(self.change.take());
    }

    /// Save, then acknowledge, and answer. If the disk does not take it, nothing that was taken
    /// since is acknowledged or answered: again a little later. An error is the socket's.
    pub(crate) async fn settle(
        &mut self,
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        sub: &mut client_core::Subscription,
    ) -> client_core::Result<()> {
        if let Some(change) = &self.change {
            if let Err(e) = change.on_disk(inner).await {
                crate::diag!("[delivery] what came in is not saved, nor acknowledged: {e}");
                self.by = tokio::time::Instant::now() + AGAIN;
                return Ok(());
            }
        }
        self.told(inner, client, sub).await
    }

    /// The socket is closing: acknowledge and answer what is on the disk already (a lock saves
    /// first). What is not acknowledged comes again, and is known then.
    pub(crate) async fn last(
        &mut self,
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        sub: &mut client_core::Subscription,
    ) {
        if self.change.as_ref().is_none_or(Change::is_on_disk) {
            let _ = self.told(inner, client, sub).await;
        }
    }

    /// It is on the disk: say so to the relay, and to who sent it.
    async fn told(
        &mut self,
        inner: &Arc<Mutex<Session>>,
        client: &Arc<Client>,
        sub: &mut client_core::Subscription,
    ) -> client_core::Result<()> {
        self.change = None;
        for placed in self.receipts.drain(..) {
            // Refused for rate, it goes again once the relay admits us — without holding up the
            // next frame.
            let (inner, client) = (inner.clone(), client.clone());
            eng().spawn(async move { cmd::receipts::post(&inner, &client, placed).await });
        }
        sub.ack_all(&std::mem::take(&mut self.ids)).await
    }
}

#[cfg(test)]
#[path = "receive_tests.rs"]
mod tests;
