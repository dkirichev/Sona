//! Group calls running without this device, kept in the sealed history while the vault is
//! locked.
//!
//! What a device knows of a call it is not in lives in the session's memory and goes with it
//! at the lock, as it must: it names who is talking to whom. But a lock in the middle of a
//! group call leaves that call running, and a device that forgot it offers to start a new one
//! at the unlock. So the lock puts it here, under the vault's key, and the unlock takes it
//! out again: an unlocked history never holds any. No room or key material: that is gone for
//! good.
//!
//! With them go the leaves this device was told of in the last minute ([`KeptLeave`]): an offer
//! sent before a leave can still be on its way, and would otherwise put whoever left back into
//! the call.

use serde::{Deserialize, Serialize};

use super::History;

/// How long after the lock it is still believed. A locked device hears no one leave, and a
/// leave waits for it only as long as a call signal lives (a minute), so the older this is
/// the likelier the call ended meanwhile.
pub const RUNNING_CALLS_KEPT_SECS: u64 = 600;

/// One group call, as this device knew it when the vault locked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningCall {
    pub group_id: String,
    pub call_instance: String,
    pub ring_id: String,
    pub coordinator: RunningCallStarter,
    /// The ring's created, ring-over and signal-over times, if this device knew them.
    pub deadline: Option<(u64, u64, u64)>,
    /// Member devices in it: (device key, username).
    pub present: Vec<(String, String)>,
    /// Members who had left it.
    pub left: Vec<String>,
    /// Our account was in it on another of our devices.
    pub elsewhere: bool,
    pub seen_at: u64,
    pub heard_at: u64,
}

/// The device that started it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningCallStarter {
    pub username: String,
    pub identity_key: String,
    pub device_id: String,
    pub reply_to_mailbox: String,
}

/// A leave this device was told of: who left which call, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptLeave {
    pub call_instance: String,
    /// The member's account key.
    pub member: String,
    /// The device that said so.
    pub device: String,
    /// The member left with it, not only that device.
    pub whole: bool,
    pub at: u64,
}

/// What a lock at `at` left (`History::running_calls`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct KeptCalls {
    at: u64,
    calls: Vec<RunningCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    leaves: Vec<KeptLeave>,
}

impl History {
    /// The vault is locking at `now`: keep these for the unlock.
    pub fn keep_running_calls(
        &mut self,
        calls: Vec<RunningCall>,
        leaves: Vec<KeptLeave>,
        now: u64,
    ) {
        let anything = !(calls.is_empty() && leaves.is_empty());
        self.running_calls = anything.then_some(KeptCalls {
            at: now,
            calls,
            leaves,
        });
    }

    /// The leaves the lock kept. Before [`take_running_calls`](Self::take_running_calls), which
    /// clears it all. (They need no limit of their own: an offer is refused by its age.)
    pub fn take_kept_leaves(&mut self) -> Vec<KeptLeave> {
        self.running_calls
            .as_mut()
            .map(|kept| std::mem::take(&mut kept.leaves))
            .unwrap_or_default()
    }

    /// The vault opened at `now`: what the lock kept, if it is recent enough to believe.
    /// Either way it is gone from here.
    pub fn take_running_calls(&mut self, now: u64) -> Vec<RunningCall> {
        self.running_calls
            .take()
            .filter(|kept| now.saturating_sub(kept.at) <= RUNNING_CALLS_KEPT_SECS)
            .map(|kept| kept.calls)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call() -> RunningCall {
        RunningCall {
            group_id: "g".into(),
            call_instance: "c".into(),
            ring_id: "r".into(),
            coordinator: RunningCallStarter {
                username: "alice".into(),
                identity_key: "ka".into(),
                device_id: "0".into(),
                reply_to_mailbox: "m".into(),
            },
            deadline: Some((1, 2, 3)),
            present: vec![("ka".into(), "alice".into())],
            left: vec!["bob".into()],
            elsewhere: false,
            seen_at: 5,
            heard_at: 6,
        }
    }

    #[test]
    fn a_lock_keeps_running_calls_for_one_unlock_soon_after() {
        let key = [7u8; 32];
        let locked = |now: u64| {
            let mut h = History::new();
            h.keep_running_calls(vec![call()], Vec::new(), now);
            h.seal(&key)
        };
        let mut h = History::open(&key, &locked(1_000));
        assert_eq!(h.take_running_calls(1_060), vec![call()]);
        assert!(h.take_running_calls(1_060).is_empty(), "taken twice");
        // Too long ago: the call may well be over, and it is not offered later either.
        let mut h = History::open(&key, &locked(1_000));
        assert!(h
            .take_running_calls(1_001 + RUNNING_CALLS_KEPT_SECS)
            .is_empty());
        assert!(h.take_running_calls(1_000).is_empty());
    }

    /// Leaves go through the vault with the calls, and without any; a store without them (an
    /// older build's) reads as none, and one with them opens there as the calls alone.
    #[test]
    fn leaves_go_through_the_vault() {
        let key = [7u8; 32];
        let leave = KeptLeave {
            call_instance: "c".into(),
            member: "kb".into(),
            device: "kb2".into(),
            whole: true,
            at: 990,
        };
        for calls in [vec![call()], Vec::new()] {
            let mut h = History::new();
            h.keep_running_calls(calls.clone(), vec![leave.clone()], 1_000);
            let mut h = History::open(&key, &h.seal(&key));
            assert_eq!(h.take_kept_leaves(), vec![leave.clone()]);
            assert_eq!(h.take_running_calls(1_010), calls);
        }
        let old = serde_json::json!({ "at": 1_000, "calls": [] });
        let old: KeptCalls = serde_json::from_value(old).unwrap();
        assert!(old.leaves.is_empty());
        #[derive(Deserialize)]
        struct Older {
            at: u64,
            calls: Vec<RunningCall>,
        }
        let mut h = History::new();
        h.keep_running_calls(vec![call()], vec![leave], 1_000);
        let json = serde_json::to_value(&h).unwrap();
        let older: Older = serde_json::from_value(json["running_calls"].clone()).unwrap();
        assert_eq!((older.at, older.calls), (1_000, vec![call()]));
    }

    /// Nothing kept leaves the stored history as an older build writes and reads it.
    #[test]
    fn nothing_kept_writes_nothing() {
        let mut h = History::new();
        h.keep_running_calls(Vec::new(), Vec::new(), 1_000);
        let json = serde_json::to_value(&h).unwrap();
        assert!(json.get("running_calls").is_none());
        let mut old: History = serde_json::from_value(json).unwrap();
        assert!(old.take_running_calls(1_000).is_empty());
    }
}
