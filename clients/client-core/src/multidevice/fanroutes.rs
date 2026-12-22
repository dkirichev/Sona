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
use crate::Reuse;

/// The KT-verified rosters for one fan-out — the recipients' (one contact, or the members of a
/// group) and our own — fetched without the account.
#[derive(Debug, Clone)]
pub struct FanRoutes {
    pub(super) theirs: Vec<(String, (ResolvedDevices, RosterUpdate))>,
    pub(super) my_username: String,
    pub(super) me: (ResolvedDevices, RosterUpdate),
    /// One of them is a resolve made earlier and reused (see [`Client::fetch_fan_routes`]).
    reused: bool,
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
        })
    }
}

impl FanRoutes {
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
        self.missing_of(client, account, my_device_id)
            .into_iter()
            .map(|(_, device)| device)
            .collect()
    }

    /// [`missing`](Self::missing), each with the username of the account it is a device of.
    pub fn missing_of(
        &self,
        client: &Client,
        account: &Account,
        my_device_id: &str,
    ) -> Vec<(&str, DeviceRoute)> {
        let of = |name, devices| {
            let missing = client.missing_device_sessions(account, name, devices);
            missing.into_iter().map(move |device| (name, device))
        };
        self.theirs
            .iter()
            .flat_map(|(name, (devices, _))| of(name.as_str(), devices))
            .chain(
                of(self.my_username.as_str(), &self.me.0)
                    .filter(|(_, device)| device.device_id != my_device_id),
            )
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
