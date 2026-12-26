//! What a block took back that is neither a message nor a change of one: a reaction, a pin, the
//! conversation's timer.
//!
//! It showed here as done, and was still on its way when the contact was blocked. When they are
//! not blocked any more it goes to all their devices after all — as it stands by then, once,
//! however often it was changed ([`crate::Client::say_again`]). So only what it was about is put
//! down, not what it said.
//!
//! A build that does not know this list ignores it: what was taken back stays so.

use super::*;
use crate::ChatPayload;

/// How many are kept (oldest forgotten first), and for how long.
const KEPT: usize = 1000;
const KEEP_SECS: u64 = 30 * 24 * 3600;

/// Something set in the conversation with a contact, of which they are told how it stands: one of
/// our reactions, whether a message is pinned, or the timer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    /// None: the timer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    msg_id: Option<String>,
    /// None: whether that message is pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emoji: Option<String>,
}

impl Setting {
    pub fn reaction(msg_id: &str, emoji: &str) -> Self {
        Self {
            msg_id: Some(msg_id.to_string()),
            emoji: Some(emoji.to_string()),
        }
    }

    pub fn pin(msg_id: &str) -> Self {
        Self {
            msg_id: Some(msg_id.to_string()),
            emoji: None,
        }
    }

    pub fn timer() -> Self {
        Self::default()
    }
}

/// One that was taken back, and is to be told again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TakenBack {
    pub(crate) convo: String,
    pub(crate) what: Setting,
    /// The devices that have been told again: mailbox and key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) told: Vec<(String, String)>,
    since: u64,
}

impl History {
    /// These did not reach every device of `convo`'s contact.
    pub(super) fn take_back(&mut self, convo: &str, settings: Vec<Setting>) {
        for what in settings {
            self.taken_back
                .retain(|t| t.convo != convo || t.what != what);
            self.taken_back.push(TakenBack {
                convo: convo.to_string(),
                what,
                told: Vec::new(),
                since: unix_now(),
            });
        }
        let excess = self.taken_back.len().saturating_sub(KEPT);
        self.taken_back.drain(..excess);
    }

    /// What the contact of `convo` is to be told again, unless they are blocked.
    pub(crate) fn taken_back_in(&self, convo: &str) -> Vec<TakenBack> {
        if self.taken_back.is_empty() || self.peer_blocked(convo) {
            return Vec::new();
        }
        let its = self.taken_back.iter().filter(|t| t.convo == convo);
        its.cloned().collect()
    }

    /// The conversations with something to be told again to somebody who is not blocked. What is
    /// long past is forgotten.
    pub fn taken_back_convos(&mut self, now: u64) -> Vec<String> {
        self.taken_back
            .retain(|t| now.saturating_sub(t.since) < KEEP_SECS);
        let mut out: Vec<String> = Vec::new();
        for t in &self.taken_back {
            if !out.contains(&t.convo) && !self.peer_blocked(&t.convo) {
                out.push(t.convo.clone());
            }
        }
        out
    }

    /// `what` of `convo` as it is now, for the wire. `None`: the message is gone.
    pub(crate) fn as_it_stands(
        &self,
        convo: &str,
        what: &Setting,
        now: u64,
    ) -> Option<ChatPayload> {
        let Some(msg_id) = &what.msg_id else {
            let secs = self.timer(convo);
            let me = self.self_primary_key.as_ref();
            let me = me.and_then(|key| self.introduced.get(key));
            let at = self.timer_set(convo).map(|(at, _)| at);
            return Some(ChatPayload::Timer {
                secs,
                at,
                from: me.cloned().unwrap_or_default(),
            });
        };
        let m = self.message(convo, msg_id)?;
        let msg_id = msg_id.clone();
        Some(match &what.emoji {
            None => ChatPayload::PinMsg {
                msg_id,
                pin: m.pinned,
            },
            Some(emoji) => ChatPayload::Reaction {
                target_msg_id: msg_id,
                emoji: emoji.clone(),
                add: m
                    .reactions
                    .iter()
                    .any(|r| r.reactor.is_empty() && r.emoji == *emoji),
                ts: now,
            },
        })
    }

    /// `told` have it again; with `all`, that is everybody it is for.
    pub(crate) fn told_again(&mut self, t: &TakenBack, told: Vec<(String, String)>, all: bool) {
        let is = |other: &TakenBack| other.convo == t.convo && other.what == t.what;
        if all {
            self.taken_back.retain(|other| !is(other));
        } else if let Some(t) = self.taken_back.iter_mut().find(|other| is(other)) {
            t.told.extend(told);
        }
    }

    /// The conversation with the contact `from` goes on under their key `to`.
    pub(super) fn taken_back_moves(&mut self, from: &str, to: &str) {
        let its = self.taken_back.iter_mut().filter(|t| t.convo == from);
        its.for_each(|t| t.convo = to.to_string());
    }
}
