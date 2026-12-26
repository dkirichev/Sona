//! The account's list of devices gets a new one, or loses one.
//!
//! Both are done in steps, so that a shell asks the relay without holding its session: what is
//! listed now ([`Client::listed`]), the next list ([`Client::with_device`],
//! [`Client::without_device`]; no network), its publication ([`Client::publish_list`]), and what
//! this device keeps of it ([`Client::adopt_list`]; no network).
//!
//! From the moment a device is listed everybody who writes to the account seals to it as well,
//! and for that needs one-time keys of it at the relay, which takes them only for a device that
//! is listed. So the new device signs its first keys before it shows its code and leaves them,
//! sealed under the code's secret, for the primary, which puts them on the relay right behind the
//! new list. The primary can then begin a session with it at once, and whatever reaches only the
//! primary from there on is passed on to the new device: it waits in its mailbox.

use kt_log::KeyProof;

use super::handover::from_key;
use super::*;
use crate::api::keyproof::own_key_proof;
use crate::history::handover::Piece;
use crate::OneTimeKeys;

/// So many keys: each of the devices that write to it needs one, until it brings more by itself.
const FIRST_KEYS: usize = 50;
/// A batch of keys is a few kilobytes: anything larger is something else.
const MOST_FOR_KEYS: usize = 128 * 1024;

/// What is listed now, and what the new device left for the relay.
pub struct Listed {
    roster: Option<KtRosterEntry>,
    keys: Option<OneTimeKeys>,
}

impl Listed {
    /// The list, if it is this account's own: signed by it, and no older than the one it knows.
    /// The next one is made of it and signed here, so what is in it is not taken from the relay.
    fn ours(&mut self, account: &Account, history: &History) -> Result<Option<KtRosterEntry>> {
        let us = account.kt_claim_entry(now());
        let valid = |r: &KtRosterEntry| r.validate_against(&us).is_ok();
        let known = history.pinned_roster(account.account_id());
        let list = match self.roster.take() {
            Some(list) if valid(&list) => Some(list),
            // (Whoever had this name before us had a list too.)
            Some(_) if known.is_none() => None,
            Some(_) => {
                return Err(ClientError::Protocol(
                    "published roster is stale — try again shortly".into(),
                ));
            }
            None => None,
        };
        let number = list.as_ref().map(|list| list.seq);
        match known {
            Some(known) if number.is_none_or(|n| n < known.seq) => Err(RosterRollback {
                username: account.account_id().to_string(),
                pinned_seq: known.seq,
                served_seq: number.unwrap_or(0),
            }
            .into()),
            _ => Ok(list),
        }
    }
}

/// The next list, and what goes with it.
pub struct NextList {
    /// `None`: the device is listed already, by the same keys (the answer to an earlier attempt
    /// was lost, or what came after it did not get through).
    roster: Option<KtRosterEntry>,
    proof: Option<KeyProof>,
    records: Vec<DeviceRecord>,
    seq: u64,
    /// The new device's first keys, until they are on the relay.
    pub keys: Option<OneTimeKeys>,
    /// What to begin a session with it with.
    pub bundle: Option<protocol_types::PreKeyBundle>,
}

fn keys_id(req: &LinkRequest) -> Result<String> {
    from_key(&req.link_secret_b64, "sona-link-keys-v1", 16)
        .ok_or_else(|| ClientError::Protocol("bad link secret".into()))
}

impl Client {
    /// (New device) Its first one-time keys, sealed for whoever has the code `req`, and where
    /// they go ([`put_piece`](Self::put_piece)). Network-free, and a change of `account`: the
    /// caller writes that first.
    pub fn first_keys(&self, account: &mut Account, req: &LinkRequest) -> Result<Piece> {
        let mailbox = self.device_mailbox(account.account_id(), &req.device_id)?;
        let keys = Self::sign_one_time_keys(account, &mailbox, FIRST_KEYS);
        let keys = serde_json::to_vec(&keys).expect("OneTimeKeys serializes");
        Piece::sealed_under(keys_id(req)?, &req.link_secret_b64, &keys)
    }

    /// (Primary) What is listed for the account now, and what the device of `req` left.
    pub async fn listed(&self, username_hash: &str, req: Option<&LinkRequest>) -> Result<Listed> {
        let (roster, keys) = tokio::join!(self.fetch_own_roster(username_hash), async {
            match req {
                Some(req) => self.keys_left(username_hash, req).await,
                None => None,
            }
        });
        Ok(Listed {
            roster: roster?,
            keys,
        })
    }

    /// Only a help: a device that left none brings them itself, once it is approved.
    async fn keys_left(&self, username_hash: &str, req: &LinkRequest) -> Option<OneTimeKeys> {
        if !req.takes_parts() {
            return None;
        }
        let id = keys_id(req).ok()?;
        let sealed = self.get_piece(&id, MOST_FOR_KEYS).await.ok()??;
        let code = csync::link_secret_from_b64(&req.link_secret_b64)?;
        let keys = csync::open_provisioning(&code, &sealed).ok()?;
        let keys: OneTimeKeys = serde_json::from_slice(&keys).ok()?;
        let its = self.device_mailbox_from_hash(username_hash, &req.device_id);
        (its.ok()? == keys.mailbox).then_some(keys)
    }

    /// (Primary) The list with the device of `req` in it as well. Network-free.
    pub fn with_device(
        &self,
        account: &Account,
        history: &History,
        mut listed: Listed,
        req: &LinkRequest,
    ) -> Result<NextList> {
        let username_hash = account.identity_hash().as_str().to_string();
        // No plaintext username travels in the request (an intercepted code must not reveal
        // who is linking). We don't need one to bind the account: the device record's
        // proof-of-possession is signed over THIS account's username hash, so a request made
        // for any other account fails `req.record.verify(&username_hash)` below.
        if req.device_id == PRIMARY_DEVICE_ID || !req.record.device_id_well_formed() {
            return Err(ClientError::Protocol("malformed device id".into()));
        }
        if req.record.device_id != req.device_id || !req.record.verify(&username_hash) {
            return Err(ClientError::Protocol(
                "device proof-of-possession invalid".into(),
            ));
        }
        // The next epoch = the existing devices, by their own signed records, + the new one.
        let (mut records, seq) = match listed.ours(account, history)? {
            Some(prev) => (prev.devices, prev.seq + 1),
            None => (
                vec![account.device_record(&username_hash, PRIMARY_DEVICE_ID, now())],
                0,
            ),
        };
        let mut next = NextList {
            roster: None,
            proof: None,
            records: Vec::new(),
            seq,
            keys: listed.keys,
            bundle: None,
        };
        let same = |d: &&DeviceRecord| d.device_id == req.record.device_id;
        match records.iter().find(same) {
            Some(d)
                if d.identity_key != req.record.identity_key
                    || d.signing_key != req.record.signing_key =>
            {
                return Err(ClientError::Protocol("device already linked".into()));
            }
            Some(_) => next.seq = seq - 1,
            None => {
                if records.len() + 1 > MAX_DEVICES {
                    return Err(ClientError::Protocol("device limit reached".into()));
                }
                records.push(req.record.clone());
                next.roster = Some(account.kt_roster_entry(seq, records.clone(), now()));
                next.proof = own_key_proof(account);
            }
        }
        next.records = records;
        Ok(next)
    }

    /// (Primary) The list without the device `device_id`. Network-free.
    pub fn without_device(
        &self,
        account: &Account,
        history: &History,
        mut listed: Listed,
        device_id: &str,
    ) -> Result<NextList> {
        if device_id == PRIMARY_DEVICE_ID {
            return Err(ClientError::Protocol(
                "cannot revoke the primary device".into(),
            ));
        }
        let prev = listed
            .ours(account, history)?
            .ok_or_else(|| ClientError::Protocol("no roster to revoke from".into()))?;
        if !prev.devices.iter().any(|d| d.device_id == device_id) {
            return Err(ClientError::Protocol("no such device".into()));
        }
        let (seq, mut records) = (prev.seq + 1, prev.devices);
        records.retain(|d| d.device_id != device_id);
        Ok(NextList {
            roster: Some(account.kt_roster_entry(seq, records.clone(), now())),
            proof: own_key_proof(account),
            records,
            seq,
            keys: None,
            bundle: None,
        })
    }

    /// (Primary) Put `next` on the relay, and the new device's keys behind it.
    pub async fn publish_list(&self, next: &mut NextList) -> Result<()> {
        let new = next.roster.is_some();
        if let Some(roster) = &next.roster {
            self.post_roster(roster, next.proof.take()).await?;
        }
        if let Some(keys) = &next.keys {
            // What went wrong here is made good later (`stock_linked` again).
            if let Ok(bundle) = self.stock_linked(keys, new).await {
                (next.keys, next.bundle) = (None, bundle);
            }
        }
        Ok(())
    }

    /// (Primary) Put the first keys of a device that was just listed on the relay, unless it has
    /// some there (`new`: it cannot have), and get what a session with it begins with. A batch
    /// whose answer was lost is not simply sent again: see
    /// [`sign_one_time_keys`](Self::sign_one_time_keys).
    pub async fn stock_linked(
        &self,
        keys: &OneTimeKeys,
        new: bool,
    ) -> Result<Option<protocol_types::PreKeyBundle>> {
        if new || self.one_time_keys_gone(&keys.mailbox).await? {
            self.upload_one_time_keys(keys).await?;
        }
        let bundle = self
            .http
            .get_once(format!("{}/v1/bundle/{}", self.base_url, keys.mailbox));
        let bundle = bundle.send().await?;
        if !bundle.status().is_success() {
            return Ok(None);
        }
        Ok(bundle.json().await.ok())
    }

    /// (Primary) What this device keeps of `next`, once it is published. Returns its epoch.
    pub fn adopt_list(&self, account: &Account, history: &mut History, next: &NextList) -> u64 {
        let username = account.account_id().to_string();
        let primary_key = account.ratchet_ref().identity_key();
        history.set_self_device(PRIMARY_DEVICE_ID, true);
        history.set_self_keys(&primary_key, &account.ratchet_ref().signing_key());
        history.set_self_roster_seq(next.seq);
        let devices: Vec<RosterDevice> = next
            .records
            .iter()
            .map(|d| RosterDevice {
                device_id: d.device_id.clone(),
                identity_key: d.identity_key.clone(),
                signing_key: d.signing_key.clone(),
            })
            .collect();
        // pin_roster is monotonic; our own publish never rolls back. The binding did
        // not change here — carry its pinned position forward.
        let before = history.pinned_roster(&username);
        let bseq = before.map_or(0, |p| p.binding_seq);
        let gone = before.into_iter().flat_map(|p| &p.devices);
        let gone = gone.map(|d| d.identity_key.clone());
        let gone = gone.filter(|key| devices.iter().all(|d| d.identity_key != *key));
        let gone: Vec<String> = gone.collect();
        let _ = history.pin_roster(&username, bseq, next.seq, &primary_key, devices);
        history.tell_of_unlinked(next.seq, gone);
        next.seq
    }

    /// (Primary) Has nobody ever opened our device `device_id`? Once one is, the relay has the proof
    /// of its key. `keyless`: it is one older than 0.1.76 and says it by keys of its own, too.
    pub async fn was_never_opened(
        &self,
        username: &str,
        device_id: &str,
        keyless: bool,
    ) -> Result<bool> {
        let (us, _) = self.fetch_account_devices(username).await?;
        let it = us.devices.iter().find(|d| d.device_id == device_id);
        let proven = |key: &str| us.proven.iter().any(|(identity, _)| identity == key);
        if it.is_some_and(|d| proven(&d.identity_key)) {
            return Ok(false);
        }
        Ok(!keyless || self.has_no_keys(username, device_id).await?)
    }

    /// (Primary) Begin a session with a device of our own that was just listed: what reaches
    /// only this one is passed on to it from now on. Network-free. True if there is one after it.
    pub fn know_linked(
        account: &mut Account,
        history: &History,
        bundle: &protocol_types::PreKeyBundle,
    ) -> bool {
        let key = &bundle.identity_key;
        if !history.is_own_device(key) {
            return false;
        }
        account.ratchet_ref().has_session(key)
            || account.ratchet().establish_outbound(bundle).is_ok()
    }

    /// (Primary) All of it for a new device, with everything held throughout. Returns the
    /// list's epoch.
    pub async fn enroll_device(
        &self,
        account: &Account,
        history: &mut History,
        req: &LinkRequest,
    ) -> Result<u64> {
        let listed = self
            .listed(account.identity_hash().as_str(), Some(req))
            .await?;
        let mut next = self.with_device(account, history, listed, req)?;
        self.publish_list(&mut next).await?;
        Ok(self.adopt_list(account, history, &next))
    }

    /// Remove a device from our account: publish a roster epoch without it (revocation).
    /// The relay drops the device's mailbox directory record on publish, so its socket
    /// auth and any *new* inbound sessions stop at once; peers drop its session when they
    /// next resolve our roster. Only the primary can do this.
    pub async fn revoke_device(
        &self,
        account: &Account,
        history: &mut History,
        device_id: &str,
    ) -> Result<u64> {
        let listed = self.listed(account.identity_hash().as_str(), None).await?;
        let mut next = self.without_device(account, history, listed, device_id)?;
        self.publish_list(&mut next).await?;
        Ok(self.adopt_list(account, history, &next))
    }
}

#[cfg(test)]
#[path = "enroll_tests.rs"]
mod tests;
