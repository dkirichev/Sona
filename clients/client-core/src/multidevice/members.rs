//! Whom a message to a group goes to.
//!
//! A group lists its members by username and identity key, and what is sent to it goes to the
//! devices that key transparency shows for the *name*. The two can part: a name that was given
//! up can be registered by somebody else, and an account's key changes when its primary role
//! moves to another device. So before anything is sealed for a member, the key the name is
//! bound to now is compared with the one the group lists. Where they differ, the name's own
//! chain of bindings says which of the two it is ([`Client::fetch_key_chain`]): every step
//! signed by the key before it is the same owner; a step that is not is a new one.
//!
//! A new owner gets nothing. Nor does a name that never had to do with the listed key, or one
//! whose answer cannot be believed. None of them keeps the others from getting it: that member
//! is left out ([`LeftOut`]), and the group's thread says so once ([`History::note_left_out`]).

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use super::*;
use crate::history::{KeyChange, LeftOut, Listed, WhyLeftOut};
use crate::{GroupMember, KeyChain, KeyHistory, Reuse};

/// What was found out about names that lead to another key than the one a group lists. Facts
/// about the log, so they hold for as long as the client does.
#[derive(Default)]
pub(crate) struct Owners {
    /// (name, listed key, key now) to: is it theirs still?
    known: StdMutex<HashMap<(String, String, String), Reach>>,
    /// When the relay last said that it does not know the question. (It may be another version
    /// by the time it is asked again.)
    unsupported: StdMutex<Option<Instant>>,
}

/// How long a relay that does not know the question is not asked again.
const UNSUPPORTED_FOR: Duration = Duration::from_secs(600);

/// Is somebody to be reached, and if not, why?
type Reach = std::result::Result<(), WhyLeftOut>;

/// Does `chain` begin as it must for the key it was asked about, going by the key's own proof or
/// by what is known here: the signing key that goes with it, and whether the name was bound to it
/// itself (then the way cannot begin at an account it was linked to)? `None` if nothing is known.
fn begins_right(chain: &KeyHistory, key: &str, signer: Option<&str>, bound: bool) -> Option<bool> {
    if bound && chain.entries[0].identity_key != key {
        return Some(false);
    }
    // (That a proof agrees with the beginning was checked with the chain.)
    if chain.proven.iter().any(|(proven, _)| proven == key) {
        return Some(true);
    }
    signer.map(|signer| signer == chain.from_signer)
}

impl Client {
    /// Is the username of the member `of`, bound to the key `now`, still theirs?
    ///
    /// It is if the key the group lists was handed on, signature by signature, to the one the
    /// name has now, whether it was the account's or a linked device's (a group made on one
    /// lists that device's key). It is not if a new owner claimed the name on the way, nor if
    /// the name never had anything to do with the listed key, nor if the way begins otherwise
    /// than what is known here of that key. A relay that does not know the
    /// question leaves it at the name. An error only if the relay could not be asked.
    pub(crate) async fn name_still_theirs(
        &self,
        of: &Listed,
        now: &str,
        patient: bool,
    ) -> Result<Reach> {
        if let Some(known) = self.known_theirs(of, now) {
            return Ok(known);
        }
        let (name, listed) = (&of.member.username, &of.member.identity_key);
        let same = |chain: &KeyHistory| {
            let same = chain.same_owner();
            same.then_some(()).ok_or(WhyLeftOut::NewOwner)
        };
        let reach = match self.fetch_key_chain(name, listed, patient).await {
            // (Bound anew since `now` was looked up: the next look finds that.)
            Ok(KeyChain::Bindings(chain))
                if begins_right(&chain, listed, of.signer.as_deref(), of.bound) == Some(false) =>
            {
                return Ok(Err(WhyLeftOut::Refused));
            }
            Ok(KeyChain::Bindings(chain)) if chain.latest().identity_key != now => {
                return Ok(same(&chain));
            }
            Ok(KeyChain::Bindings(chain)) => same(&chain),
            Ok(KeyChain::NeverBound) => Err(WhyLeftOut::NotTheirs),
            Ok(KeyChain::Unsupported) => {
                *self.owners.unsupported.lock().unwrap() = Some(Instant::now());
                return Ok(Ok(()));
            }
            Err(e) if e.will_pass() => return Err(e),
            Err(_) => return Ok(Err(WhyLeftOut::Refused)),
        };
        let key = (name.clone(), listed.clone(), now.to_string());
        self.owners.known.lock().unwrap().insert(key, reach);
        Ok(reach)
    }

    /// [`name_still_theirs`](Self::name_still_theirs) as far as it is known without asking.
    fn known_theirs(&self, of: &Listed, now: &str) -> Option<Reach> {
        let member = &of.member;
        if member.identity_key == now || of.now.as_deref() == Some(now) {
            return Some(Ok(()));
        }
        let key = (
            member.username.clone(),
            member.identity_key.clone(),
            now.to_string(),
        );
        let known = self.owners.known.lock().unwrap().get(&key).copied();
        let unsupported = *self.owners.unsupported.lock().unwrap();
        known.or_else(|| {
            unsupported
                .is_some_and(|at| at.elapsed() < UNSUPPORTED_FOR)
                .then_some(Ok(()))
        })
    }

    /// Is `member`'s name known, without asking, to lead to them still?
    pub(crate) fn name_is_theirs(&self, history: &History, member: &GroupMember) -> bool {
        history
            .name_leads_to(&member.username)
            .is_none_or(|now| self.known_theirs(&history.listed(member), now) == Some(Ok(())))
    }

    /// The network half of a message to a group: every member's roster, and ours, as
    /// [`fetch_routes`](Self::fetch_routes) gets them. A member whose name has a new owner, or
    /// is not to be found, is left out ([`FanRoutes::left_out`]) and does not keep the rest
    /// from being reached. Fails only where asking again may help, or on our own name.
    pub async fn fetch_member_routes(
        &self,
        members: &[Listed],
        my_username: &str,
        reuse: Reuse,
    ) -> Result<FanRoutes> {
        let mut members = members.to_vec();
        members.retain(|m| m.member.username != my_username);
        let names = members.iter().map(|m| m.member.username.as_str());
        let mut names: Vec<&str> = names.collect();
        names.push(my_username);
        let mut answers = self
            .resolve_each(&names, reuse, &|e: &ClientError| e.will_pass())
            .await?;
        // (A relay that no longer lets us in may say so by knowing nobody: not us either.)
        let (me, reused_me) = answers.pop().expect("ours is the last of them")?;
        let me_key = me.0.primary_key.clone();
        let mut routes = FanRoutes::of_group(my_username, me, reused_me);
        for (listed, answer) in members.iter().zip(answers) {
            let member = &listed.member;
            let why = match answer {
                Ok((answer, reused)) => {
                    let now = &answer.0.primary_key;
                    if *now == me_key {
                        continue; // us, under a username we had
                    }
                    match self.name_still_theirs(listed, now, true).await? {
                        Ok(()) => {
                            routes.add_member(member, answer, reused);
                            continue;
                        }
                        Err(why) => why,
                    }
                }
                Err(e) if e.is_not_found() => WhyLeftOut::Unknown,
                Err(_) => WhyLeftOut::Refused,
            };
            routes.leave_out(member, why);
        }
        Ok(routes)
    }

    /// `member`'s devices for something sealed now, by a caller that holds the account: as
    /// [`fetch_member_routes`](Self::fetch_member_routes) finds them, pinned.
    pub(crate) async fn member_devices(
        &self,
        history: &mut History,
        member: &GroupMember,
    ) -> Result<std::result::Result<ResolvedDevices, WhyLeftOut>> {
        let name = member.username.as_str();
        let devices = match self.resolve_account_devices_reusing(history, name).await {
            Ok(devices) => devices,
            Err(e) if e.will_pass() => return Err(e),
            Err(e) if e.is_not_found() => return Ok(Err(WhyLeftOut::Unknown)),
            Err(_) => return Ok(Err(WhyLeftOut::Refused)),
        };
        let reach = self
            .name_still_theirs(&history.listed(member), &devices.primary_key, false)
            .await?;
        Ok(reach.map(|()| devices))
    }

    /// Ask the relay about members whose name, as last resolved, leads to another key than
    /// their group lists ([`History::parted_members`]), for a caller that seals without the
    /// network afterwards (a call's rings): those to leave out, and those reached. Hand both to
    /// [`History::note_left_out`].
    pub async fn check_member_names(
        &self,
        parted: &[(Listed, String)],
    ) -> Result<(Vec<LeftOut>, Vec<GroupMember>)> {
        let (mut left_out, mut reached) = (Vec::new(), Vec::new());
        for (of, now) in parted {
            match self.name_still_theirs(of, now, false).await? {
                Ok(()) => reached.push(of.member.clone()),
                Err(why) => left_out.push(LeftOut::new(&of.member, why)),
            }
        }
        Ok((left_out, reached))
    }

    /// The contact to send to for `member` over one session, opened if there is none. `None`
    /// if the member's name leads to somebody else now, or nowhere.
    pub(crate) async fn reach_member(
        &self,
        account: &mut Account,
        member: &GroupMember,
    ) -> Result<Option<Contact>> {
        if account.ratchet_ref().has_session(&member.identity_key) {
            return self.member_contact(account, member).await.map(Some);
        }
        let found = match self.discover(account, &member.username).await {
            Ok(found) => found,
            Err(e) if e.will_pass() => return Err(e),
            Err(_) => return Ok(None),
        };
        let of = Listed::only(member);
        let theirs = self.name_still_theirs(&of, &found.identity_key, false);
        match theirs.await? {
            Ok(()) => self.start_session(account, &found).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// Did whoever held the key they are known by hand their name on to the key it has now
    /// themselves? The bindings on the way must be signed each by the one before, starting with
    /// the signing key that goes with the known key: by its holder's own proof, or as it is
    /// known here. For the key of a linked device, not known to have been an account's: starting
    /// with the account it was linked to, if nothing known here contradicts that. `false` also
    /// where nobody can tell; an error only if the relay could not be asked.
    pub async fn handed_on(&self, change: &KeyChange, patient: bool) -> Result<bool> {
        let asked = self.fetch_key_chain(&change.username, &change.from, patient);
        let chain = match asked.await {
            Ok(KeyChain::Bindings(chain)) => chain,
            Ok(KeyChain::NeverBound | KeyChain::Unsupported) => return Ok(false),
            Err(e) if e.will_pass() => return Err(e),
            Err(_) => return Ok(false),
        };
        let from_them = begins_right(&chain, &change.from, change.signer.as_deref(), change.bound)
            .unwrap_or(chain.entries[0].identity_key != change.from);
        Ok(from_them && chain.latest().identity_key == change.to && chain.same_owner())
    }

    /// Whose `username` is now, for a contact who says it is theirs: `None` if its owner gave
    /// it up (they go by another name since).
    pub async fn look_up_name(&self, username: &str) -> Result<Option<ResolvedDevices>> {
        let hash = IdentityHash::from_identifier(username).as_str().to_string();
        let binding = self.fetch_verified_entry_headed(&hash, false).await?.0;
        if binding.released {
            return Ok(None);
        }
        Ok(Some(self.fetch_account_devices(username).await?.0))
    }

    /// Resolve each of `names`, waiting out the relay's rate refusals: the answers, a name the
    /// relay does not have left out. An error if any of them could not be answered.
    pub async fn look_up(
        &self,
        names: &[&str],
        reuse: Reuse,
    ) -> Result<Vec<(String, (ResolvedDevices, RosterUpdate))>> {
        let stops = |e: &ClientError| !e.is_not_found();
        let answers = self.resolve_each(names, reuse, &stops).await?;
        Ok(names
            .iter()
            .zip(answers)
            .filter_map(|(name, answer)| Some((name.to_string(), answer.ok()?.0)))
            .collect())
    }
}
