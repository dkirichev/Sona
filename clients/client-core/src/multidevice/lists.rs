//! A group's list that its admin's device signs by itself (`history::renewal`): confirmed with
//! key transparency first, and signed.

use super::*;
use crate::history::{KeyChange, NewList};
use crate::{GroupAdmin, GroupEpoch, KeyChain};

/// What key transparency says of a [`NewList`].
#[derive(Debug, Clone)]
pub enum Confirmed {
    /// It is as the list says. With the signing key of the account it is handed over to, if it
    /// is.
    Yes { new_admin: Option<String> },
    /// These names are not, or not any more, those members': each with the key it is bound to now
    /// ([`History::note_name_given_up`]).
    No(Vec<(String, Option<String>)>),
    /// These members' keys were handed on since, by themselves: each with what their name leads
    /// to now.
    Moved(Vec<(KeyChange, ResolvedDevices)>),
    /// This device's key never was our account's: there is nothing to hand over
    /// ([`History::note_never_primary`]).
    NeverPrimary,
    /// Our own account is not as this device knows it.
    NotOurs,
}

impl Client {
    /// Ask key transparency about everything `list` says otherwise than the list before it.
    /// `identity_key`: this device's. An error only if the relay could not be asked.
    pub async fn confirm_list(&self, list: &NewList, identity_key: &str) -> Result<Confirmed> {
        let (mut gone, mut moved) = (Vec::new(), Vec::new());
        for known in &list.changed {
            let member = &known.member;
            let name = &member.username;
            let found = match self.look_up_name(name).await {
                Ok(found) => found,
                Err(e) if e.will_pass() => return Err(e),
                Err(_) => None,
            };
            let Some(now) = found else {
                gone.push((name.clone(), None));
                continue;
            };
            if now.primary_key == member.identity_key {
                continue;
            }
            let change = known.moved_to(&now.primary_key);
            if self.handed_on(&change, true).await? {
                moved.push((change, now));
            } else {
                gone.push((name.clone(), Some(now.primary_key)));
            }
        }
        if !gone.is_empty() {
            return Ok(Confirmed::No(gone));
        }
        if !moved.is_empty() {
            return Ok(Confirmed::Moved(moved));
        }
        let Some(us) = &list.hands_over else {
            return Ok(Confirmed::Yes { new_admin: None });
        };
        let found = match self.fetch_account_devices(&us.username).await {
            Ok((found, _)) => found,
            Err(e) if e.will_pass() => return Err(e),
            Err(_) => return Ok(Confirmed::NotOurs),
        };
        if !list.was_account {
            match self.fetch_key_chain(&us.username, identity_key, true).await {
                Ok(KeyChain::Bindings(chain)) if chain.entries[0].identity_key == identity_key => {}
                Ok(_) => return Ok(Confirmed::NeverPrimary),
                Err(e) if e.will_pass() => return Err(e),
                Err(_) => return Ok(Confirmed::NotOurs),
            }
        }
        let device = |key: &str| found.devices.iter().find(|d| d.identity_key == key);
        let signer = device(&us.identity_key).map(|d| d.signing_key.clone());
        let ours = found.primary_key == us.identity_key && device(identity_key).is_some();
        Ok(match signer.filter(|signer| ours && !signer.is_empty()) {
            Some(signer) => Confirmed::Yes {
                new_admin: Some(signer),
            },
            None => Confirmed::NotOurs,
        })
    }

    /// Sign `list`, confirmed, as the epoch after `admin`'s. `new_admin`: the signing key of our
    /// account's primary device now, if the list is handed over to it.
    pub fn sign_list(
        &self,
        account: &Account,
        admin: &GroupAdmin,
        list: &NewList,
        new_admin: Option<&str>,
    ) -> Result<GroupEpoch> {
        let (Some(us), Some(signer)) = (&list.hands_over, new_admin) else {
            return self.group_membership_epoch(account, admin, &list.group_id, &list.members);
        };
        self.group_handover_epoch(account, admin, &list.group_id, &list.members, us, signer)
    }
}
