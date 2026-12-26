//! How long messages stay in a conversation. The contact sets it as well as we do, on any device of
//! either, so each time it is set has a time of its own, and what was set last stands: on both sides,
//! in whatever order it is heard, and on a device that was away for long (it is among what our
//! devices tell each other, [`OwnSetting::Timer`]).

use super::own_settings::unix_now_ms;
use super::*;

/// A time further ahead than this is no clock that is a little fast.
const FAR_OFF_MS: u64 = 365 * 24 * 3600 * 1000;

/// The timer of a conversation as it was before the user set another.
#[derive(Debug)]
pub struct TimerBefore(String, Option<u64>, Option<SetAt>);

impl History {
    /// The user sets how long messages stay in the conversation with `peer`. What was set before, to
    /// give it back ([`timer_back`](Self::timer_back)) if nobody can be told.
    pub fn set_timer_here(&mut self, peer: &str, secs: Option<u64>) -> TimerBefore {
        let set = OwnSetting::Timer {
            of: peer.to_string(),
            secs,
        };
        let kept = self.setting(&set.slot()).cloned();
        let before = TimerBefore(peer.to_string(), self.timer(peer), kept);
        self.set_down(set);
        self.set_timer(peer, secs);
        before
    }

    /// Nobody could be told: it is as it was.
    pub fn timer_back(&mut self, before: TimerBefore) {
        let TimerBefore(peer, secs, kept) = before;
        self.set_timer(&peer, secs);
        let slot = OwnSetting::Timer { of: peer, secs }.slot();
        self.own_settings.put_back(&slot, kept);
    }

    /// When the timer of the conversation with `peer` was set, and on which device; the contact's
    /// have no name here.
    pub(crate) fn timer_set(&self, peer: &str) -> Option<(u64, String)> {
        let secs = self.timer(peer);
        let of = peer.to_string();
        let it = self.setting(&OwnSetting::Timer { of, secs }.slot())?;
        let stands = matches!(it.set, OwnSetting::Timer { secs: s, .. } if s == secs);
        stands.then(|| (it.at, it.by.clone()))
    }

    /// Is it written down that anybody has set the timer of the conversation with `peer`, or turned
    /// it off?
    pub(super) fn timer_was_set(&self, peer: &str) -> bool {
        let (of, secs) = (peer.to_string(), None);
        let slot = match peer {
            crate::NOTE_TO_SELF_PEER => OwnSetting::NotesTimer { secs }.slot(),
            _ => OwnSetting::Timer { of, secs }.slot(),
        };
        self.setting(&slot).is_some()
    }

    /// The contact or another device of ours has set the timer of `convo`: it stands if nothing
    /// later does. `set`: when and where; a version that does not say so means after all that was
    /// set before.
    pub(super) fn timer_told(
        &mut self,
        convo: &str,
        secs: Option<u64>,
        set: Option<(u64, String)>,
    ) {
        let of = convo.to_string();
        let set_to = OwnSetting::Timer { of, secs };
        let last = self.setting(&set_to.slot()).map_or(0, |it| it.at);
        let next = last.max(self.own_settings.gone_at(convo).unwrap_or(0));
        let sane = unix_now_ms().saturating_add(FAR_OFF_MS);
        let (at, by) = set
            .filter(|(at, _)| *at < sane)
            .unwrap_or_else(|| (next.saturating_add(1), String::new()));
        self.conversations.entry(convo.to_string()).or_default();
        self.adopt_setting(SetAt {
            set: set_to,
            at,
            by,
        });
    }
}
