//! What became of the posts of a waiting message's copies (see `unsent`).
//!
//! The relay's answer says whether it has a copy. While a post is out, and when it ended with
//! no answer, only one thing is certain: that the relay may have it. A message that fails then
//! (its recipient was blocked, say) has perhaps been read already. It must not be shown as not
//! sent, deleting it has to be said to them, and an edit cannot simply change what was typed.
//!
//! That is known after a restart, too. A sealed message may have been posted since the history was
//! last written, whatever that says: it counts as perhaps there. (To know better, each post would
//! have to wait for a write that says it is about to be made.) One that is only typed again may
//! have got there all the same, when its post was out as it was taken back: that is written with
//! it.

use super::*;
use protocol_types::Envelope;

/// What this process knows of a sealed message's posts, beyond what the outbox says (an
/// envelope leaves it when the relay is known to have it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Posts {
    /// The devices whose copy is being posted now: mailbox and identity key.
    out: Vec<(String, String)>,
    /// One ended without an answer: the relay may have that copy.
    unanswered: bool,
}

/// `Unsent::posts` as it is stored: whether a copy may be at the relay.
pub(super) mod at_rest {
    use super::Posts;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(posts: &Posts, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bool(!posts.nowhere())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Posts, D::Error> {
        Ok(Posts {
            unanswered: bool::deserialize(d)?,
            ..Posts::default()
        })
    }
}

impl Posts {
    /// The relay has no copy that nothing here says it has.
    pub(super) fn nowhere(&self) -> bool {
        !self.unanswered && self.out.is_empty()
    }

    /// These mailboxes are no longer its recipient's.
    pub(super) fn forget(&mut self, gone: &[String]) {
        self.out.retain(|(mailbox, _)| !gone.contains(mailbox));
    }
}

impl Unsent {
    /// May a copy of it be at the relay that nothing here says is?
    pub(super) fn may_be_there(&self) -> bool {
        !self.posts.nowhere()
    }

    /// It failed, and all the same somebody has it, or may: "not sent" would not be true.
    pub fn in_doubt(&self) -> bool {
        self.failed.is_some() && (self.sealed.is_some() || self.may_be_there())
    }

    /// Sent again after it failed in doubt, and its recipient's devices were not compared since.
    pub fn to_be_compared(&self) -> bool {
        self.sealed.as_ref().is_some_and(|s| s.checked_at == 0)
    }

    /// The post of `env`, one of its copies, is over: the device it was for.
    fn post_over(&mut self, env: &Envelope) -> Option<(String, String)> {
        if env.msg_id != self.msg_id {
            return None;
        }
        let to = env.to.as_str();
        let at = self
            .posts
            .out
            .iter()
            .position(|(mailbox, _)| mailbox == to)?;
        Some(self.posts.out.remove(at))
    }
}

impl History {
    /// The history was opened from the disk: any sealed copy may have been posted since it was
    /// written.
    pub(super) fn unsent_reopened(&mut self) {
        for m in self.unsent.iter_mut().filter(|m| m.sealed.is_some()) {
            m.posts.unanswered = true;
        }
    }

    /// `env` is about to be posted. Until its answer ([`outbox_accepted`](Self::outbox_accepted),
    /// [`outbox_refused`](Self::outbox_refused), [`outbox_unanswered`](Self::outbox_unanswered))
    /// the relay may have it.
    pub fn outbox_posting(&mut self, env: &Envelope) {
        let Some(m) = self.unsent.iter_mut().find(|m| m.carries(env)) else {
            return;
        };
        let to = env.to.as_str();
        let device = m
            .sealed
            .iter()
            .flat_map(|s| &s.devices)
            .find(|(mailbox, _)| mailbox == to);
        if let Some(device) = device.filter(|d| !m.posts.out.contains(d)) {
            m.posts.out.push(device.clone());
        }
    }

    /// The post of `env` ended with neither: it stays in the outbox. `may_be_in`: the relay may
    /// have it all the same.
    pub fn outbox_unanswered(&mut self, env: &Envelope, may_be_in: bool) {
        for m in &mut self.unsent {
            if m.post_over(env).is_some() {
                m.posts.unanswered |= may_be_in;
            }
        }
    }

    /// The waiting message `env` is a copy of. (One that failed, or is sent again, while the
    /// post was out counts it among its copies no more.)
    fn unsent_of(&self, env: &Envelope) -> Option<String> {
        let posted = |m: &Unsent| {
            m.msg_id == env.msg_id && m.posts.out.iter().any(|(to, _)| to == env.to.as_str())
        };
        self.unsent
            .iter()
            .find(|m| m.carries(env) || posted(m))
            .map(|m| m.msg_id.clone())
    }

    /// The relay has `env`: it leaves the outbox. If it was the last copy a waiting message
    /// was waiting for, the message is out. So is one to a contact that failed while this copy
    /// was being posted: they have it.
    pub fn outbox_accepted(&mut self, env: &Envelope) -> Option<Settled> {
        let of = self.unsent_of(env);
        self.outbox_ack(env);
        let id = of?;
        let m = self.unsent_mut(&id)?;
        let device = m.post_over(env);
        if let Some((device, sealed)) = device.zip(m.sealed.as_mut()) {
            if !sealed.devices.contains(&device) {
                sealed.devices.push(device);
            }
        }
        if m.failed.is_some() {
            if m.group || m.sealed.is_none() {
                m.posts.unanswered = true;
                return None; // the others do not have it; or it is not in the thread any more
            }
            let mut m = m.clone();
            m.failed = None;
            self.unsent.retain(|u| u.msg_id != id);
            return Some(Settled::Out(m));
        }
        if m.to_be_compared() {
            return None; // who else is to get it is found out first
        }
        self.settle_unsent(&id)
    }

    /// [`outbox_accepted`](Self::outbox_accepted) for one that got in at `at`, while the history
    /// was locked. If the last look at its recipient's devices was long over by then, one may
    /// have been added that has no copy: the message is not out before they are compared. (Not
    /// one about to disappear: whoever has it has seen most of its time go by.)
    pub fn outbox_landed(&mut self, env: &Envelope, at: u64, now: u64) -> Option<Settled> {
        let m = self.unsent.iter_mut().find(|m| m.carries(env));
        let sealed = m.and_then(|m| m.sealed.as_mut());
        if let Some(sealed) = sealed.filter(|s| s.needs_check(at) && !s.outlived(now)) {
            sealed.checked_at = 0;
        }
        self.outbox_accepted(env)
    }

    /// The relay will never take `env` (`why`): it leaves the outbox. If it carried a waiting
    /// message that got in nowhere, the message has failed; one that got in somewhere is out.
    pub fn outbox_refused(&mut self, env: &Envelope, why: &str) -> Option<Settled> {
        let of = self.unsent_of(env);
        self.outbox_ack(env);
        let id = of?;
        let m = self.unsent_mut(&id)?;
        m.post_over(env);
        if m.failed.is_some() || m.to_be_compared() {
            return None; // said already, or to be tried afresh
        }
        let sealed = m.sealed.as_mut()?;
        sealed.devices.retain(|(to, _)| to != env.to.as_str());
        if sealed.devices.is_empty() {
            // An earlier post of these envelopes without an answer was not taken either.
            m.posts = Posts::default();
            self.fail_one_unsent(&id, why);
            return self.unsent_by_id(&id).cloned().map(Settled::Failed);
        }
        self.settle_unsent(&id)
    }
}
