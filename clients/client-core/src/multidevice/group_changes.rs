//! What a group is still to be told ([`crate::history::GroupNews`]), sealed for every device of
//! everybody it is for.
//!
//! One place, whatever it is, so that all of it keeps the same rules. Nothing is posted here: the
//! copies go into the durable outbox, behind what waits there for the same device, and the caller
//! writes the account and the history before anything of it is posted. A device gets what it is
//! told in the order it was done here; one that cannot be sealed for yet does not get what comes
//! after either, and keeps nothing from the others.

use super::unsent::{group_payload, Target};
use super::*;
use crate::history::{PendingGroupChange, Unsent};
use crate::GroupMember;

/// For how long the relay has to say that it has no keys for any device of a member before the
/// group's thread says that nothing reaches them.
pub const KEYLESS_NOTED_SECS: u64 = 240;

/// What telling a group came to ([`Client::tell_group`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToldGroup {
    /// The account or the history changed: they are to be written, and the outbox drained.
    pub changed: bool,
    /// The outbox is full: the rest goes when there is room.
    pub no_room: bool,
    /// Something is for somebody who is not in the routes: ask again.
    pub ask_again: bool,
    /// Something is longer than any message can be. Nobody ever gets it, so it is off the list,
    /// and holds up nothing that was done after it.
    pub too_long: bool,
    /// Something could not be sealed for a device there is a session with: why. That device waits,
    /// as one without keys does, but this is not cured by keys: somebody has to hear of it.
    pub failed: Option<String>,
}

/// One change, as far as this round got with it.
#[derive(Default)]
struct Told {
    sealed_for: Vec<Target>,
    without: Vec<Target>,
    /// Whose devices those `without` are.
    to: Vec<GroupMember>,
}

impl Client {
    /// Seal what `group_id` is still to be told for the devices in `routes`
    /// ([`fetch_member_routes`](Self::fetch_member_routes) for
    /// [`History::group_changes_for`]), into the outbox, for as long as that holds no more than
    /// `room`. A member who is not in `routes` at all (the list changed while the relay was asked)
    /// is told in the next round. Network-free.
    ///
    /// Not before everything was read that waited at the relay, if something of it depends on that
    /// ([`History::group_waits_to_read`]).
    ///
    /// A device waits for its copy while there is no session with it, and behind what it is owed
    /// of the group from before. If there is one and the copy cannot be sealed all the same, it
    /// waits too, and the caller is told ([`ToldGroup::failed`]).
    pub fn tell_group(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        group_id: &str,
        room: usize,
    ) -> Result<ToldGroup> {
        let mut told = ToldGroup::default();
        history.lists_as_of_now(group_id, now());
        let pending = history.group_changes_in(group_id);
        if pending.is_empty() {
            return Ok(told);
        }
        let (_, ours) = self.all_targets(routes, history)?;
        let mut behind: Vec<Target> = Vec::new();
        for c in &pending {
            let Some(payload) = c.payload() else {
                history.group_change_done(&c.id);
                told.changed = true;
                continue;
            };
            if let Err(ClientError::TooLong) = crate::textlimit::padded(&payload) {
                history.group_change_done(&c.id);
                (told.changed, told.too_long) = (true, true);
                continue;
            }
            let (all_asked, targets) = self.whom(routes, history, c, &ours)?;
            let mut now = Told::default();
            for (to, member) in targets {
                if c.sealed_for.contains(&to) || now.sealed_for.contains(&to) {
                    continue;
                }
                // One of many that a device missed: they go as what it is owed does.
                let enough = c.looked && history.outbox_count(&to.0) >= OWED_AT_ONCE;
                let waits = behind.contains(&to)
                    || enough
                    || !account.ratchet_ref().has_session(&to.1)
                    || history.owed_first(group_id, &to.1);
                if !waits && history.outbox_load() >= room {
                    told.no_room = true;
                    break;
                }
                let sealed = (!waits).then(|| seal_copy(account, &to, &payload, &c.id));
                let sealed = sealed
                    .and_then(|sealed| sealed.map_err(|e| told.failed = Some(e.to_string())).ok());
                match sealed {
                    Some(envelope) => {
                        history.outbox_push_about(vec![envelope], 0, c.about.as_deref());
                        now.sealed_for.push(to);
                    }
                    None => {
                        now.to.extend(member.filter(|m| !now.to.contains(m)));
                        behind.push(to.clone());
                        now.without.push(to);
                    }
                }
            }
            let looked = all_asked && !told.no_room;
            told.changed |= !now.sealed_for.is_empty() || (looked && !c.looked);
            told.ask_again |= !all_asked;
            history.group_change_told(&c.id, now.sealed_for, now.without, looked, now.to);
            if told.no_room {
                break;
            }
        }
        Ok(told)
    }

    /// The devices `c` is for, by `routes`, each with the member whose it is (`None`: ours); and
    /// whether every member it is for was asked about.
    #[allow(clippy::type_complexity)]
    fn whom(
        &self,
        routes: &FanRoutes,
        history: &History,
        c: &PendingGroupChange,
        ours: &[Target],
    ) -> Result<(bool, Vec<(Target, Option<GroupMember>)>)> {
        let mut all_asked = true;
        let mut targets: Vec<(Target, Option<GroupMember>)> = Vec::new();
        for m in &c.to {
            if history.is_me(m, &routes.my_username) {
                continue;
            }
            match routes.found(&m.identity_key) {
                None => all_asked = false,
                Some(None) => {} // left out, or ourselves
                Some(Some((name, devices))) => {
                    let its = self.targets(name, devices)?;
                    targets.extend(its.into_iter().map(|to| (to, Some(m.clone()))));
                }
            }
        }
        targets.extend(ours.iter().map(|to| (to.clone(), None)));
        Ok((all_asked, targets))
    }

    /// [`tell_group`](Self::tell_group) on a relay that does not know of devices: one copy for
    /// each member, over the one session with them, which may have to be opened first (network,
    /// with the account held). What was sealed before an error stays sealed.
    pub async fn tell_group_single(
        &self,
        account: &mut Account,
        history: &mut History,
        group_id: &str,
    ) -> Result<bool> {
        history.lists_as_of_now(group_id, now());
        let pending = history.group_changes_in(group_id);
        for c in &pending {
            if let Some(payload) = c.payload() {
                let has = |key: &str| c.sealed_for.iter().any(|(_, k)| k == key);
                let to: Vec<_> = c.to.iter().filter(|m| !has(&m.identity_key)).collect();
                let (sealed, met) = self
                    .seal_single(account, history, &to, &payload, &c.id)
                    .await;
                let devices = sealed.iter().zip(to).map(|(env, m)| {
                    let mailbox = env.as_ref().map(|e| e.to.as_str().to_string());
                    (mailbox.unwrap_or_default(), m.identity_key.clone())
                });
                history.group_change_told(&c.id, devices.collect(), Vec::new(), false, Vec::new());
                let sealed = sealed.into_iter().flatten().collect();
                history.outbox_push_about(sealed, 0, c.about.as_deref());
                met?;
            }
            history.group_change_done(&c.id);
        }
        Ok(!pending.is_empty())
    }

    /// One copy of `payload` for each of `to`, in their order (`None`: us, or nobody to be reached
    /// under that name), up to the first error that may pass.
    async fn seal_single(
        &self,
        account: &mut Account,
        history: &History,
        to: &[&GroupMember],
        payload: &ChatPayload,
        id: &str,
    ) -> (Vec<Option<Envelope>>, Result<()>) {
        let me = account.account_id().to_string();
        let mut sealed = Vec::new();
        for m in to {
            if history.is_me(m, &me) || m.identity_key == account.ratchet_ref().identity_key() {
                sealed.push(None);
                continue;
            }
            let contact = match self.reach_member(account, m).await {
                Ok(contact) => contact,
                Err(e) if e.will_pass() => return (sealed, Err(e)),
                Err(_) => None,
            };
            sealed.push(contact.and_then(|c| {
                seal_payload_to(account, &c.identity_hash, &c.identity_key, payload, id).ok()
            }));
        }
        (sealed, Ok(()))
    }

    /// The message `m` to a group on such a relay, for each member. The caller records it, puts the
    /// copies into the outbox and writes both before they are posted.
    pub async fn seal_group_message_single(
        &self,
        account: &mut Account,
        history: &History,
        m: &Unsent,
        sent_at: u64,
    ) -> Result<Vec<Envelope>> {
        let members = history.group(&m.convo).map(|g| g.members.clone());
        let members = members.unwrap_or_default();
        let timer = history.group_timer(&m.convo).unwrap_or(0);
        let payload = group_payload(m, sent_at, timer, None, None);
        let to: Vec<_> = members.iter().collect();
        let sealed = self.seal_single(account, history, &to, &payload, &m.msg_id);
        let (sealed, met) = sealed.await;
        met?;
        Ok(sealed.into_iter().flatten().collect())
    }

    /// We are about to leave `group_id`, and what was written to it before that goes first. What is
    /// sealed stays in the outbox. What was only typed goes on the list of what the group is told,
    /// because the group will not be here to look anything up in. `with_picture`: as for
    /// [`seal_owed`](Self::seal_owed). The caller puts down that we left, and deletes the group.
    pub fn send_before_leaving(
        &self,
        history: &mut History,
        group_id: &str,
        with_picture: impl Fn(Unsent) -> Unsent,
    ) {
        let timer = history.group_timer(group_id).unwrap_or(0);
        for m in history.let_go_unsent(group_id) {
            let mut m = with_picture(m);
            if m.picture.is_none() {
                m.sticker = None; // the words that stand for it
            }
            let said = group_payload(&m, now(), timer, None, None);
            history.tell_message(group_id, &m, &said, now());
        }
    }
}

/// `payload` for the device `to`.
fn seal_copy(
    account: &mut Account,
    to: &Target,
    payload: &ChatPayload,
    id: &str,
) -> Result<Envelope> {
    #[cfg(test)]
    if tests::BROKEN.with_borrow(|broken| broken.contains(&to.1)) {
        return Err(ClientError::Crypto("a session that does not work".into()));
    }
    seal_payload_to(account, &to.0, &to.1, payload, id)
}

impl FanRoutes {
    /// Say in the thread of `group_id` which members nothing reaches because the relay has no keys
    /// for any device of theirs, once it has been saying so for [`KEYLESS_NOTED_SECS`]: since the
    /// first thing they are owed there. Whether that was news.
    pub fn note_without_keys(
        &self,
        account: &Account,
        history: &mut History,
        group_id: &str,
        now: u64,
    ) -> bool {
        let has =
            |d: &crate::history::RosterDevice| account.ratchet_ref().has_session(&d.identity_key);
        let (mut with, mut without) = (Vec::new(), Vec::new());
        for m in self.members() {
            let Some(Some((_, found))) = self.found(&m.identity_key) else {
                continue;
            };
            let keys = || found.devices.iter().map(|d| d.identity_key.as_str());
            if found.devices.iter().any(has) {
                with.push(m.clone());
            } else if !found.devices.is_empty() && keys().all(|key| self.has_no_keys(key)) {
                let since = history.group_waits_since(group_id, &keys().collect::<Vec<_>>());
                if since.is_some_and(|since| now.saturating_sub(since) >= KEYLESS_NOTED_SECS) {
                    without.push(m.clone());
                }
            }
        }
        history.note_without_keys(group_id, &without, &with, now)
    }
}

#[cfg(test)]
#[path = "group_changes_tests.rs"]
mod tests;
