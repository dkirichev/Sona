use super::*;
use crate::api::keyproof::proven_pairs;

/// One device of an account and the mailbox its sealed copies are posted to.
#[derive(Debug, Clone)]
pub struct DeviceRoute {
    pub device_id: String,
    pub identity_key: String,
    /// Mailbox hash — `device_mailbox_hash(account_hash, device_id)`.
    pub mailbox: String,
}

/// What a fresh, KT-verified roster fetch asks the local pin to become.
///
/// Splitting the *fetch* from the *pin* is what lets a shell resolve a roster without
/// holding its session mutex: the network half needs nothing local, and the anti-rollback
/// decision is taken against live [`History`] state at apply time (never against a stale
/// snapshot taken before the fetch).
#[derive(Debug, Clone)]
pub enum RosterUpdate {
    /// The account publishes no roster. Legitimate for a single-device account, and a
    /// **downgrade attempt** when we already pinned one — unless the KT binding advanced
    /// to a different primary key, which is an ownership change the old pin cannot survive.
    Absent {
        primary_key: String,
        binding_seq: u64,
    },
    /// A roster was served and KT-verified (STH + inclusion + binding validation).
    Verified {
        binding_seq: u64,
        seq: u64,
        primary_key: String,
        devices: Vec<RosterDevice>,
    },
    /// A roster was served and proved, but does not validate against the current binding
    /// (e.g. it predates an account-key rotation). Ignored: delivery falls back to the
    /// single KT-bound key, and the existing pin is left untouched.
    Stale,
}

impl History {
    /// What a verified resolve of `username` ([`Client::fetch_account_devices`]) leaves
    /// locally: its roster pinned, fail-closed on rollback ([`apply_roster_update`]
    /// (Self::apply_roster_update)) — and, for an account with no roster, its single
    /// KT-bound key remembered for attribution ([`History::remember_kt_binding`]). Only
    /// once the pin has been settled: a rollback remembers nothing. Refused too: keys that do
    /// not belong together ([`PinRefused::OtherSigner`]).
    pub fn apply_resolved(
        &mut self,
        username: &str,
        resolved: &ResolvedDevices,
        update: &RosterUpdate,
    ) -> std::result::Result<(), PinRefused> {
        self.note_proven(&resolved.proven);
        self.check_signer(username, resolved)?;
        self.apply_roster_update(username, update)?;
        self.remember_bound_keys(username, resolved);
        if resolved.roster_seq.is_none() {
            self.remember_kt_binding(username, &resolved.primary_key);
        }
        Ok(())
    }

    /// Apply a [`RosterUpdate`] to the local pin, fail-closed on rollback.
    pub fn apply_roster_update(
        &mut self,
        username: &str,
        update: &RosterUpdate,
    ) -> std::result::Result<(), RosterRollback> {
        match update {
            RosterUpdate::Stale => Ok(()),
            RosterUpdate::Absent {
                primary_key,
                binding_seq,
            } => {
                let Some(pinned) = self.pinned_roster(username) else {
                    return Ok(());
                };
                // Ownership moved: the (verified) binding advanced past our pin to a new
                // key — a released name taken over by an owner who has not published a
                // roster yet. The old owner's pin no longer applies.
                if &pinned.primary_key != primary_key && *binding_seq > pinned.binding_seq {
                    self.clear_pinned_roster(username);
                    return Ok(());
                }
                // Same owner: an append-only roster is never deleted; a 404 after we
                // pinned one is a downgrade attempt.
                Err(RosterRollback {
                    username: username.to_string(),
                    pinned_seq: pinned.seq,
                    served_seq: 0,
                })
            }
            RosterUpdate::Verified {
                binding_seq,
                seq,
                primary_key,
                devices,
            } => self.pin_roster(username, *binding_seq, *seq, primary_key, devices.clone()),
        }
    }
}

impl History {
    /// The contact to seal for when it is one **device** that is meant: the one of `username`'s
    /// account that holds `identity_key`, at the mailbox it reads. A linked device has its own;
    /// [`contact_for`](crate::contact_for) names the account's, which only the primary reads.
    ///
    /// Out of the pinned roster, so network-free. A key that is not in it, or an account with
    /// none pinned: the account's mailbox, as `contact_for`.
    pub fn device_contact(&self, username: &str, identity_key: &str) -> Contact {
        let lists = |name: &str| {
            let devices = self.pinned_roster(name).map(|pin| pin.devices.iter());
            devices
                .into_iter()
                .flatten()
                .find(|d| d.identity_key == identity_key)
        };
        // (One linked since they changed their username is on the new name's roster only.)
        let account = self.device_owner(identity_key).unwrap_or(identity_key);
        let now = self.present_name(account);
        let now = now.filter(|now| lists(username).is_none() && lists(now).is_some());
        let username = now.unwrap_or(username);
        let mut contact = crate::contact_for(username, identity_key);
        let device = lists(username);
        if let Some(mailbox) =
            device.and_then(|d| device_mailbox_hash(&contact.identity_hash, &d.device_id))
        {
            contact.identity_hash = mailbox.as_str().to_string();
        }
        contact
    }
}

impl Client {
    /// The network half of [`resolve_account_devices`](Client::resolve_account_devices):
    /// fetch and verify the binding and roster, and report what the local pin should
    /// become. Touches no local state, so a shell may call it with every lock released.
    ///
    /// Always a fresh fetch; what it finds also replaces the answer the message paths keep
    /// for reuse (see [`crate::Reuse`]).
    pub async fn fetch_account_devices(
        &self,
        username: &str,
    ) -> Result<(ResolvedDevices, RosterUpdate)> {
        let (fetched, head) = self.fetch_account_devices_headed(username, false).await?;
        self.rate.remember_routes(username, &fetched, head);
        Ok(fetched)
    }

    /// [`fetch_account_devices`](Self::fetch_account_devices), keeping nothing, with the
    /// log's head the binding was proved against (the roster is read after it, so a log
    /// still at that head has nothing newer than either); `patient` waits out the relay's
    /// rate refusals (see `patience`).
    pub(crate) async fn fetch_account_devices_headed(
        &self,
        username: &str,
        patient: bool,
    ) -> Result<((ResolvedDevices, RosterUpdate), crate::patience::LogHead)> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        let (entry, sth, proven) = self.fetch_verified_entry_headed(&hash, patient).await?;
        let head = crate::patience::LogHead::of(&sth);
        let fetched = self
            .account_devices_for(&hash, entry, proven, patient)
            .await?;
        Ok((fetched, head))
    }

    /// [`fetch_account_devices`](Self::fetch_account_devices) of several accounts for somebody who
    /// waits for all of them (a call that is to ring): everything is asked for at once, so it takes
    /// one way to the relay and back however many they are. In order, each with its own answer.
    pub async fn fetch_accounts_devices(
        &self,
        usernames: &[String],
    ) -> Vec<Result<(ResolvedDevices, RosterUpdate)>> {
        let each = usernames
            .iter()
            .map(|username| self.fetch_at_once(username));
        futures_util::future::join_all(each).await
    }

    /// One account's devices, binding and roster asked for side by side. The roster has to be as
    /// new as the binding: one the relay served from before the binding's tree head is asked for
    /// again, so the answer is what asking for one after the other gives.
    async fn fetch_at_once(&self, username: &str) -> Result<(ResolvedDevices, RosterUpdate)> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        let (entry, roster) = tokio::join!(
            self.fetch_verified_entry_headed(&hash, false),
            self.fetch_roster(&hash, false),
        );
        let (entry, sth, proven) = entry?;
        let mut roster = roster?;
        let older = |served: &ServedRoster| served.sth.tree_size < sth.tree_size;
        if roster.as_ref().is_some_and(older) {
            roster = self.fetch_roster(&hash, false).await?;
        }
        // (That there is no roster does not say as of when: such an answer is not kept.)
        let dated = roster.is_some();
        let fetched = devices_of(entry, proven, roster);
        if dated {
            let head = crate::patience::LogHead::of(&sth);
            self.rate.remember_routes(username, &fetched, head);
        }
        Ok(fetched)
    }

    /// The roster half of a resolve, for the binding `entry` of `hash` just verified and what
    /// is `proven` of its key.
    async fn account_devices_for(
        &self,
        hash: &str,
        entry: KtEntry,
        proven: Vec<ProvenPair>,
        patient: bool,
    ) -> Result<(ResolvedDevices, RosterUpdate)> {
        let roster = self.fetch_roster(hash, patient).await?;
        Ok(devices_of(entry, proven, roster))
    }

    /// The roster the log has for `hash`, proved to be in it. `None`: it has none.
    async fn fetch_roster(&self, hash: &str, patient: bool) -> Result<Option<ServedRoster>> {
        let resp = self
            .kt_get(&format!("{}/v1/kt/roster/{hash}", self.base_url), patient)
            .await?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }

        let v: Value = resp.error_for_status()?.json().await?;
        let roster: KtRosterEntry = serde_json::from_value(v["roster"].clone())
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let sth: SignedTreeHead = serde_json::from_value(v["sth"].clone())
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let index = v["index"]
            .as_u64()
            .ok_or_else(|| ClientError::Protocol("missing index".into()))?;
        let proof_b64 = v["proof_b64"]
            .as_str()
            .ok_or_else(|| ClientError::Protocol("missing proof".into()))?;

        if !verify_sth_b64(&self.pinned_kt_key, &sth) {
            return Err(ClientError::KtVerification(
                crypto_core::kt::KtCheck::BadTreeHead,
            ));
        }
        if !verify_roster_inclusion_b64(&sth, &roster, index, proof_b64) {
            return Err(ClientError::KtVerification(
                crypto_core::kt::KtCheck::NotInLog,
            ));
        }
        let key_proofs = serde_json::from_value(v["key_proofs"].clone()).unwrap_or_default();
        Ok(Some(ServedRoster {
            roster,
            sth,
            key_proofs,
        }))
    }

    /// Which of `resolved`'s devices we cannot seal to yet, because no ratchet session
    /// with that device exists. Network-free.
    pub fn missing_device_sessions(
        &self,
        account: &Account,
        username: &str,
        resolved: &ResolvedDevices,
    ) -> Vec<DeviceRoute> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        // (In our own roster there is this device: nothing is sealed to itself.)
        let me = account.ratchet_ref().identity_key();
        resolved
            .devices
            .iter()
            .filter(|d| d.identity_key != me)
            .filter(|d| !account.ratchet_ref().has_session(&d.identity_key))
            .filter_map(|d| {
                Some(DeviceRoute {
                    device_id: d.device_id.clone(),
                    identity_key: d.identity_key.clone(),
                    mailbox: self.device_mailbox_from_hash(&hash, &d.device_id).ok()?,
                })
            })
            .collect()
    }

    /// Fetch the prekey bundle of every route, concurrently and bounded. Network only.
    ///
    /// Best effort: a route whose bundle is unreachable — or whose served identity key is
    /// not the roster-verified one — is dropped, so the caller simply cannot address that
    /// device yet. It is never substituted with an unverified key.
    pub async fn fetch_device_bundles(
        &self,
        routes: &[DeviceRoute],
    ) -> Vec<(DeviceRoute, protocol_types::PreKeyBundle)> {
        self.fetch_device_keys(routes).await.0
    }

    /// [`fetch_device_bundles`](Self::fetch_device_bundles), and the devices (their identity
    /// keys) of which the relay said that it has nothing.
    #[allow(clippy::type_complexity)]
    pub async fn fetch_device_keys(
        &self,
        routes: &[DeviceRoute],
    ) -> (
        Vec<(DeviceRoute, protocol_types::PreKeyBundle)>,
        Vec<String>,
    ) {
        use futures_util::{stream, StreamExt};
        let answers: Vec<_> = stream::iter(routes.iter().cloned())
            .map(|route| async move {
                let bundle = self.fetch_device_bundle(&route.mailbox, &route.identity_key);
                (bundle.await, route)
            })
            .buffer_unordered(8)
            .collect()
            .await;
        let (mut fetched, mut none) = (Vec::new(), Vec::new());
        for (answer, route) in answers {
            match answer {
                Ok(bundle) => fetched.push((route, bundle)),
                Err(e) if e.is_not_found() => none.push(route.identity_key),
                Err(_) => {}
            }
        }
        (fetched, none)
    }

    /// Install the sessions for already-fetched bundles. Network-free; returns how many
    /// new sessions were established.
    pub fn install_device_sessions(
        &self,
        account: &mut Account,
        fetched: &[(DeviceRoute, protocol_types::PreKeyBundle)],
    ) -> usize {
        fetched
            .iter()
            .filter(|(route, bundle)| {
                bundle.identity_key == route.identity_key
                    && !account.ratchet_ref().has_session(&route.identity_key)
                    && account.ratchet().establish_outbound(bundle).is_ok()
            })
            .count()
    }

    /// Refresh `username`'s verified roster pin and open every missing device session, so
    /// later fan-outs for that account can be prepared without any network wait.
    ///
    /// A shell that must not hold its session lock across the network calls the four
    /// steps ([`fetch_account_devices`](Self::fetch_account_devices),
    /// [`History::apply_resolved`], [`missing_device_sessions`](Self::missing_device_sessions),
    /// [`fetch_device_bundles`](Self::fetch_device_bundles) +
    /// [`install_device_sessions`](Self::install_device_sessions)) itself, taking the lock
    /// only around the two local ones.
    pub async fn warm_account_routes(
        &self,
        account: &mut Account,
        history: &mut History,
        username: &str,
    ) -> Result<ResolvedDevices> {
        let (resolved, update) = self.fetch_account_devices(username).await?;
        history.apply_resolved(username, &resolved, &update)?;
        if account.account_id() == username {
            history.adopt_self(&resolved);
        }
        let missing = self.missing_device_sessions(account, username, &resolved);
        if !missing.is_empty() {
            let fetched = self.fetch_device_bundles(&missing).await;
            self.install_device_sessions(account, &fetched);
        }
        Ok(resolved)
    }
}

/// A roster as the relay served it, proved to be in the log.
struct ServedRoster {
    roster: KtRosterEntry,
    sth: SignedTreeHead,
    key_proofs: Vec<kt_log::KeyProof>,
}

/// An account's devices: the binding `entry`, what is `proven` of its key, and its roster.
fn devices_of(
    entry: KtEntry,
    proven: Vec<ProvenPair>,
    served: Option<ServedRoster>,
) -> (ResolvedDevices, RosterUpdate) {
    let primary_key = entry.identity_key.clone();
    let single = |primary_key: String, signing_key: String| ResolvedDevices {
        devices: vec![RosterDevice {
            device_id: PRIMARY_DEVICE_ID.to_string(),
            identity_key: primary_key.clone(),
            signing_key,
        }],
        primary_key,
        roster_seq: None,
        proven: proven.clone(),
    };
    let Some(ServedRoster {
        roster, key_proofs, ..
    }) = served
    else {
        return (
            single(primary_key.clone(), entry.signing_key.clone()),
            RosterUpdate::Absent {
                primary_key,
                binding_seq: entry.seq,
            },
        );
    };
    // A roster lists a device once. One that lists a key twice says two things about it.
    let twice = |(i, d): (usize, &kt_log::DeviceRecord)| {
        let earlier = &roster.devices[..i];
        earlier.iter().any(|e| e.identity_key == d.identity_key)
    };
    let ambiguous = roster.devices.iter().enumerate().any(twice);
    if ambiguous || roster.validate_against(&entry).is_err() {
        return (single(primary_key, entry.signing_key), RosterUpdate::Stale);
    }

    let devices: Vec<RosterDevice> = roster
        .devices
        .iter()
        .map(|d| RosterDevice {
            device_id: d.device_id.clone(),
            identity_key: d.identity_key.clone(),
            signing_key: d.signing_key.clone(),
        })
        .collect();
    let named = devices
        .iter()
        .map(|d| d.identity_key.as_str())
        .filter(|key| proven.iter().all(|(identity, _)| identity != key));
    let also = proven_pairs(&key_proofs, named);
    (
        ResolvedDevices {
            primary_key: primary_key.clone(),
            roster_seq: Some(roster.seq),
            devices: devices.clone(),
            proven: proven.iter().cloned().chain(also).collect(),
        },
        RosterUpdate::Verified {
            binding_seq: entry.seq,
            seq: roster.seq,
            primary_key,
            devices,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, key: &str) -> RosterDevice {
        RosterDevice {
            device_id: id.to_string(),
            identity_key: key.to_string(),
            signing_key: format!("{key}-sig"),
        }
    }

    fn verified(binding_seq: u64, seq: u64, primary_key: &str) -> RosterUpdate {
        RosterUpdate::Verified {
            binding_seq,
            seq,
            primary_key: primary_key.to_string(),
            devices: vec![device(PRIMARY_DEVICE_ID, primary_key), device("d2", "kb")],
        }
    }

    #[test]
    fn a_verified_update_pins_and_a_lower_epoch_is_refused() {
        let mut history = History::new();
        history
            .apply_roster_update("alice", &verified(4, 7, "ka"))
            .unwrap();
        assert_eq!(history.pinned_roster("alice").unwrap().seq, 7);
        // Rollback to an older epoch of the same owner: fail closed, pin untouched.
        assert!(history
            .apply_roster_update("alice", &verified(4, 6, "ka"))
            .is_err());
        assert_eq!(history.pinned_roster("alice").unwrap().seq, 7);
    }

    #[test]
    fn a_vanished_roster_is_a_downgrade_unless_ownership_moved() {
        let mut history = History::new();
        history
            .apply_roster_update("alice", &verified(4, 7, "ka"))
            .unwrap();
        // Same owner, no roster served: an append-only roster is never deleted.
        let same_owner = RosterUpdate::Absent {
            primary_key: "ka".into(),
            binding_seq: 9,
        };
        assert!(history.apply_roster_update("alice", &same_owner).is_err());
        assert!(history.pinned_roster("alice").is_some());
        // A new owner whose binding advanced past ours legitimately has no roster yet.
        let taken_over = RosterUpdate::Absent {
            primary_key: "kz".into(),
            binding_seq: 9,
        };
        history.apply_roster_update("alice", &taken_over).unwrap();
        assert!(history.pinned_roster("alice").is_none());
    }

    #[test]
    fn a_stale_roster_leaves_the_pin_alone() {
        let mut history = History::new();
        history
            .apply_roster_update("alice", &verified(4, 7, "ka"))
            .unwrap();
        history
            .apply_roster_update("alice", &RosterUpdate::Stale)
            .unwrap();
        assert_eq!(history.pinned_roster("alice").unwrap().seq, 7);
        // And on an unpinned account it is simply a no-op.
        let mut fresh = History::new();
        fresh
            .apply_roster_update("bob", &RosterUpdate::Stale)
            .unwrap();
        assert!(fresh.pinned_roster("bob").is_none());
    }

    #[test]
    fn an_absent_roster_without_a_pin_is_ordinary_single_device() {
        let mut history = History::new();
        history
            .apply_roster_update(
                "bob",
                &RosterUpdate::Absent {
                    primary_key: "kb".into(),
                    binding_seq: 1,
                },
            )
            .unwrap();
        assert!(history.pinned_roster("bob").is_none());
    }
}
