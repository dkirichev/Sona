//! A fan-out whose network part runs first, apart from its sealing.
//!
//! [`Client::prepare_text_fanout`] fetches both accounts' rosters (and any missing device
//! bundle) while it holds the account, so a shell that guards its account with a lock held
//! that lock across the relay's round trips. Split: [`Client::fetch_fan_routes`] and
//! [`Client::fetch_device_bundles`] need no account and run with every lock released;
//! [`FanRoutes::missing`], [`Client::install_device_sessions`] and the `_routed` fan-outs
//! are local. The rosters are still pinned against the live history at sealing time, so
//! the anti-rollback decision is never taken on a snapshot.

use std::future::Future;

use futures_util::FutureExt as _;

use super::*;
use crate::history::{LeftOut, WhyLeftOut};
use crate::{GroupMember, Reuse};

/// The KT-verified rosters for one fan-out — the recipients' (one contact, or the members of a
/// group) and our own — fetched without the account.
#[derive(Debug, Clone)]
pub struct FanRoutes {
    pub(super) theirs: Vec<(String, (ResolvedDevices, RosterUpdate))>,
    pub(super) my_username: String,
    pub(super) me: (ResolvedDevices, RosterUpdate),
    /// One of them is a resolve made earlier and reused (see [`Client::fetch_fan_routes`]).
    reused: bool,
    /// For a message to a group (see `members`).
    group: Option<OfGroup>,
    /// The devices (their identity keys) the relay has no keys for, as it said just now.
    no_keys: Vec<String>,
}

/// What a group's routes know besides the rosters.
#[derive(Debug, Clone, Default)]
struct OfGroup {
    /// The members reached.
    members: Vec<GroupMember>,
    /// The names (theirs, or ours) whose roster is an earlier resolve.
    reused: Vec<String>,
    left_out: Vec<LeftOut>,
    /// Those that are ourselves, under a username we had.
    us: Vec<GroupMember>,
}

impl Client {
    /// The network half of a message's fan-out to `peer_username` from `my_username`: both
    /// rosters, verified, waiting out the relay's rate refusals (a `429` is "later": this is
    /// made with no lock held). A resolve kept from earlier is used again while the log has
    /// not moved since (one read of its tree head for both, instead of four — a burst of
    /// messages to one contact costs one resolve of each account; see [`crate::Reuse`]).
    /// Touches no local state.
    ///
    /// A kept answer the local pin refuses ([`FanRoutes::pin`]) is no reason to fail yet:
    /// ask again with [`fetch_fan_routes_fresh`](Self::fetch_fan_routes_fresh).
    pub async fn fetch_fan_routes(
        &self,
        peer_username: &str,
        my_username: &str,
    ) -> Result<FanRoutes> {
        self.fetch_routes(&[peer_username], my_username, Reuse::IfUnchanged)
            .await
    }

    /// [`fetch_fan_routes`](Self::fetch_fan_routes) for a read receipt: a resolve kept from
    /// the last [`crate::ROUTE_REUSE`] is used without asking the log ([`Reuse::IfRecent`]).
    pub async fn fetch_receipt_routes(
        &self,
        peer_username: &str,
        my_username: &str,
    ) -> Result<FanRoutes> {
        self.fetch_routes(&[peer_username], my_username, Reuse::IfRecent)
            .await
    }

    /// [`fetch_fan_routes`](Self::fetch_fan_routes) with nothing reused: both rosters asked
    /// of the relay now (patiently), and what was kept replaced.
    pub async fn fetch_fan_routes_fresh(
        &self,
        peer_username: &str,
        my_username: &str,
    ) -> Result<FanRoutes> {
        self.fetch_routes(&[peer_username], my_username, Reuse::Never)
            .await
    }

    /// [`fetch_fan_routes`](Self::fetch_fan_routes) for any recipients (a group's members;
    /// `my_username` among them is left out), a kept resolve used again as `reuse` allows.
    pub async fn fetch_routes(
        &self,
        recipients: &[&str],
        my_username: &str,
        reuse: Reuse,
    ) -> Result<FanRoutes> {
        let mut names: Vec<&str> = recipients.to_vec();
        names.retain(|n| *n != my_username);
        names.push(my_username);
        if reuse == Reuse::Never {
            for name in &names {
                self.forget_reused_route(name);
            }
        }
        let mut answers = self.resolve_patiently(&names, reuse, false).await?;
        if answers.len() != names.len() {
            return Err(ClientError::Protocol("a resolve went missing".into()));
        }
        let reused = answers.iter().any(|(_, reused)| *reused);
        let (me, _) = answers.pop().expect("ours is the last of them");
        Ok(FanRoutes {
            theirs: names
                .iter()
                .map(|n| n.to_string())
                .zip(answers.into_iter().map(|(answer, _)| answer))
                .collect(),
            my_username: my_username.to_string(),
            me,
            reused,
            group: None,
            no_keys: Vec::new(),
        })
    }
}

impl FanRoutes {
    /// A group's, with no member yet.
    pub(super) fn of_group(
        my_username: &str,
        me: (ResolvedDevices, RosterUpdate),
        reused: bool,
    ) -> Self {
        Self {
            theirs: Vec::new(),
            my_username: my_username.to_string(),
            me,
            reused,
            group: Some(OfGroup {
                reused: reused
                    .then(|| my_username.to_string())
                    .into_iter()
                    .collect(),
                ..OfGroup::default()
            }),
            no_keys: Vec::new(),
        }
    }

    pub(super) fn add_member(
        &mut self,
        member: &GroupMember,
        answer: (ResolvedDevices, RosterUpdate),
        reused: bool,
    ) {
        let group = self.group.get_or_insert_default();
        group.members.push(member.clone());
        if reused {
            group.reused.push(member.username.clone());
            self.reused = true;
        }
        self.theirs.push((member.username.clone(), answer));
    }

    pub(super) fn leave_out(&mut self, member: &GroupMember, why: WhyLeftOut) {
        let group = self.group.get_or_insert_default();
        group.left_out.push(LeftOut::new(member, why));
    }

    /// `member` of the group is ourselves.
    pub(super) fn is_us(&mut self, member: &GroupMember) {
        self.group.get_or_insert_default().us.push(member.clone());
    }

    /// The members of the group that are reached.
    pub(super) fn members(&self) -> &[GroupMember] {
        self.group.as_ref().map_or(&[], |g| &g.members)
    }

    /// What was found for the member of the group with the key `key`: the name they were asked
    /// for under, and their devices; or that nothing goes to them (`Some(None)`: left out, or
    /// ourselves). `None` if they were not asked about.
    pub(super) fn found(&self, key: &str) -> Option<Option<(&str, &ResolvedDevices)>> {
        let group = self.group.as_ref()?;
        let is = |m: &&GroupMember| m.identity_key == key;
        if let Some(member) = group.members.iter().find(is) {
            let found = self.theirs.iter().find(|(n, _)| *n == member.username);
            return found.map(|(name, (devices, _))| Some((name.as_str(), devices)));
        }
        let left_out = group.left_out.iter().any(|l| l.identity_key == key);
        (left_out || group.us.iter().any(|m| is(&m))).then_some(None)
    }

    /// The relay has just said that it has no keys for these devices
    /// ([`Client::fetch_device_keys`]).
    pub fn set_without_keys(&mut self, keys: Vec<String>) {
        self.no_keys = keys;
    }

    pub(super) fn has_no_keys(&self, key: &str) -> bool {
        self.no_keys.iter().any(|k| k == key)
    }

    /// Does this reach somebody of a group: is there a session with a device of any member's?
    pub fn reaches_somebody(&self, account: &Account) -> bool {
        self.unreachable(account).len() < self.theirs.len()
    }

    /// The members of the group that nothing goes to, and why.
    pub fn left_out(&self) -> &[LeftOut] {
        self.group.as_ref().map_or(&[], |g| &g.left_out)
    }

    /// Is a member left out for a reason that may pass (nothing to be learnt of their name now),
    /// and not because the name is somebody else's?
    pub(super) fn may_come_back(&self) -> bool {
        let passes = |l: &LeftOut| matches!(l.why, WhyLeftOut::Unknown | WhyLeftOut::Refused);
        self.left_out().iter().any(passes)
    }

    /// Is this for a group none of whose members can be reached?
    pub fn reaches_nobody(&self) -> bool {
        self.theirs.is_empty() && !self.left_out().is_empty()
    }

    /// Say in the thread of `group_id` whom this does not reach, where that is news
    /// ([`History::note_left_out`]).
    pub fn note_left_out(&self, history: &mut History, group_id: &str, at: u64) -> bool {
        self.group
            .as_ref()
            .is_some_and(|g| history.note_left_out(group_id, &g.left_out, &g.members, at))
    }

    /// [`pin`](Self::pin), for a group: a member whose roster is refused is left out instead of
    /// failing the rest. One that was only an earlier resolve is no reason yet: those are
    /// returned, to be asked for again ([`Client::forget_reused_route`]).
    pub fn pin_members(&mut self, history: &mut History) -> Result<Vec<String>> {
        let group = self.group.get_or_insert_default();
        let mut again = Vec::new();
        match history.apply_resolved(&self.my_username, &self.me.0, &self.me.1) {
            Ok(()) => {}
            Err(_) if group.reused.contains(&self.my_username) => {
                again.push(self.my_username.clone());
            }
            Err(refused) => return Err(refused.into()),
        }
        self.theirs.retain(|(name, (devices, update))| {
            if history.apply_resolved(name, devices, update).is_ok() {
                return true;
            }
            if group.reused.contains(name) {
                again.push(name.clone());
            } else {
                let refused = group.members.iter().filter(|m| m.username == *name);
                let refused = refused.map(|m| LeftOut::new(m, WhyLeftOut::Refused));
                group.left_out.extend(refused.collect::<Vec<_>>());
            }
            group.members.retain(|m| m.username != *name);
            false
        });
        Ok(again)
    }

    /// The devices the fan-out would seal to and has no session with yet: the recipients', and
    /// ours other than `my_device_id`. Fetch their bundles without the account
    /// ([`Client::fetch_device_bundles`]) and install them with it
    /// ([`Client::install_device_sessions`]). Network-free.
    pub fn missing(
        &self,
        client: &Client,
        account: &Account,
        my_device_id: &str,
    ) -> Vec<DeviceRoute> {
        let theirs = self.theirs.iter().flat_map(|(name, (devices, _))| {
            client.missing_device_sessions(account, name, devices)
        });
        let ours = client.missing_device_sessions(account, &self.my_username, &self.me.0);
        theirs
            .chain(ours.into_iter().filter(|d| d.device_id != my_device_id))
            .collect()
    }

    /// The recipients no copy can be sealed for: accounts with devices, and a session with none
    /// of them. (One without a session among others that have one is owed its copy; see
    /// [`crate::history::Owed`].)
    pub fn unreachable(&self, account: &Account) -> Vec<&str> {
        let has =
            |d: &crate::history::RosterDevice| account.ratchet_ref().has_session(&d.identity_key);
        self.theirs
            .iter()
            .filter(|(_, (r, _))| !r.devices.is_empty() && !r.devices.iter().any(has))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Pin the rosters against the live history now (fail-closed on rollback), as the
    /// sealing does again. For a caller that can still ask the relay: if this refuses a
    /// [`reused`](Self::reused) answer, fetch fresh
    /// ([`Client::fetch_fan_routes_fresh`]) and pin that before failing — a reused answer
    /// may only be older than a pin that a fresh one would pass.
    pub fn pin(&self, history: &mut History) -> Result<()> {
        for (name, (devices, update)) in &self.theirs {
            history.apply_resolved(name, devices, update)?;
        }
        history.apply_resolved(&self.my_username, &self.me.0, &self.me.1)?;
        Ok(())
    }

    /// The key the log binds `username` to, if it is one of the recipients.
    pub fn primary_key(&self, username: &str) -> Option<&str> {
        self.theirs
            .iter()
            .find(|(name, _)| name == username)
            .map(|(_, (devices, _))| devices.primary_key.as_str())
    }

    /// Is one of the rosters a reused resolve rather than one fetched for this call?
    pub fn reused(&self) -> bool {
        self.reused
    }

    /// Pin both rosters against the live history (fail-closed on rollback), as
    /// [`Client::resolve_account_devices`] does, and hand back the devices to seal to.
    pub(crate) fn apply(
        &self,
        history: &mut History,
        peer_username: &str,
        my_username: &str,
    ) -> Result<(ResolvedDevices, ResolvedDevices)> {
        let peer = match self.theirs.as_slice() {
            [(name, (devices, _))] if name == peer_username && my_username == self.my_username => {
                devices.clone()
            }
            _ => {
                return Err(ClientError::Protocol(
                    "these routes were fetched for another conversation".into(),
                ))
            }
        };
        self.pin(history)?;
        Ok((peer, self.me.0.clone()))
    }
}

impl Client {
    /// A session with the device `expected_key` at `mailbox_hash`: opened from its bundle
    /// when there is none (network), or — for a fan-out over [`FanRoutes`], which waits on
    /// nothing — required to exist already.
    pub(crate) async fn device_session(
        &self,
        routes: Option<&FanRoutes>,
        account: &mut Account,
        mailbox_hash: &str,
        expected_key: &str,
    ) -> Result<()> {
        if routes.is_none() {
            return self
                .ensure_device_session(account, mailbox_hash, expected_key)
                .await;
        }
        if account.ratchet_ref().has_session(expected_key) {
            Ok(())
        } else {
            Err(ClientError::Protocol(
                "no session with one of the devices yet (its keys could not be fetched)".into(),
            ))
        }
    }
}

/// Run a fan-out over [`FanRoutes`] to its end at once: it awaits nothing that can wait,
/// and if it ever did, that would be a network wait under the caller's lock — refuse it.
pub(crate) fn routed<T>(fanout: impl Future<Output = Result<T>>) -> Result<T> {
    fanout.now_or_never().unwrap_or_else(|| {
        Err(ClientError::Protocol(
            "a fan-out over fetched routes waited on the network".into(),
        ))
    })
}
