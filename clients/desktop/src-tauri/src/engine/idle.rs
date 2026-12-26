//! Locking after a while without use, while the app is not in front. This is a SECURITY setting,
//! and the webview's own timer freezes in the background (docs/NOTIFICATIONS.md §7.3), so the
//! engine keeps this half; the page's timer covers idle-while-on-screen.
//!
//! The time is the wall's: a phone or a laptop that sleeps stops every other clock, and the time it
//! slept is time nobody used the app. So whoever comes back is not let in before that is looked at.

use super::*;
use std::time::Duration;

/// How often a deferred background auto-lock re-checks whether the call it is waiting on
/// has ended. Short enough that the vault closes promptly after a call, long enough that
/// a long call costs a handful of lock acquisitions rather than a poll loop.
const IN_CALL_LOCK_RECHECK_SECS: u64 = 30;
/// How often the wall clock is looked at while the time runs.
const STEP_SECS: u64 = 30;

/// The app is not in front.
#[derive(Default)]
pub(super) struct Away {
    /// Counts each change of it: whoever waits for an older one gives up.
    epoch: u64,
    /// Since when (unix seconds), or since a call kept it open.
    since: Option<u64>,
}

impl Engine {
    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Relaxed);
        // (Not in front once more, as when a call's own window goes: it counts from now again. But
        // what is over is over.)
        let since = (!focused).then(crate::now_secs);
        let (epoch, before) = {
            let mut away = self.away.lock().unwrap();
            away.epoch += 1;
            (away.epoch, std::mem::replace(&mut away.since, since))
        };
        let engine: &'static Engine = global();
        self.spawn(async move {
            if let Some(before) = before {
                engine.lock_if_long_away(before).await;
            }
            if let Some(since) = since {
                engine.lock_when_long_away(epoch, since).await;
            }
        });
    }

    /// The setting, while there is something to lock.
    async fn locks_after(&self) -> Option<u64> {
        let s = self.session.lock().await;
        let secs = s.prefs.lock_after_secs.filter(|secs| *secs > 0)?;
        s.account.is_some().then_some(secs)
    }

    /// "In a call" is `call_slot_free`, not just a connected one: `do_lock` also
    /// cancels a ring, an answer waiting on the caller's winner acknowledgement, and
    /// a reconnect. A ring that lands inside the auto-lock window is exactly the
    /// case this timer must not destroy, and it is the likeliest one — the phone is
    /// unfocused because it is asleep, which is when calls arrive.
    async fn in_a_call(&self) -> bool {
        let s = self.session.lock().await;
        s.account.is_some() && !crate::call_slot_free(&s)
    }

    /// It was not in front since `since`, until now.
    async fn lock_if_long_away(&self, since: u64) {
        let Some(after) = self.locks_after().await else {
            return;
        };
        if crate::now_secs().saturating_sub(since) >= after && !self.in_a_call().await {
            self.lock_for_idleness().await;
        }
    }

    async fn lock_when_long_away(&self, epoch: u64, since: u64) {
        let Some(after) = self.locks_after().await else {
            return;
        };
        // Focus came back (or flapped): not idle in the background.
        let over = || self.away.lock().unwrap().epoch != epoch || self.is_focused();
        // (Counted here too, for a wall clock that is set back.)
        let mut waited = crate::now_secs().saturating_sub(since);
        while waited < after {
            let step = STEP_SECS.min(after - waited);
            tokio::time::sleep(Duration::from_secs(step)).await;
            if over() {
                return;
            }
            waited = (waited + step).max(crate::now_secs().saturating_sub(since));
        }
        // A call in progress is not an idle app (`internal/CALL_PLAN.md` §8). Locking takes the
        // session keys out of memory and the call's with them, and a phone in a call is
        // *supposed* to have its screen off — which is exactly the state this timer
        // reads as idle. Wait it out and lock when the call ends; an explicit lock from
        // the user still hangs up, because that one was asked for.
        while self.in_a_call().await {
            {
                let mut away = self.away.lock().unwrap();
                if away.epoch == epoch {
                    away.since = Some(crate::now_secs());
                }
            }
            tokio::time::sleep(Duration::from_secs(IN_CALL_LOCK_RECHECK_SECS)).await;
            if over() {
                return;
            }
        }
        if !over() {
            self.lock_for_idleness().await;
        }
    }

    async fn lock_for_idleness(&self) {
        // `do_lock` owns the connection state now: only it knows whether the process
        // hold was kept for a wake transport (E-2). Overriding it here would put the
        // auto-lock back on the "locked means unreachable" path the manual lock just
        // came off.
        crate::do_lock(&self.session).await;
        // Tell a (possibly frozen) UI; it re-checks app_status on resume anyway.
        self.emit("locked", ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The device slept meanwhile, so no timer ran out: whoever comes back finds it locked.
    #[tokio::test]
    async fn time_that_the_device_slept_counts_when_the_app_comes_back() {
        let _device = crate::test_device::take().await;
        let engine = global();
        let open = || async {
            let account = crypto_core::create_account_with_username("maya", "Test-Password-123!");
            let mut s = engine.session.lock().await;
            s.account = Some(account.unwrap().0);
            s.prefs.lock_after_secs = Some(300);
        };
        let comes_back_after = |secs: u64| async move {
            engine.set_focused(false);
            engine.away.lock().unwrap().since = Some(crate::now_secs() - secs);
            engine.set_focused(true);
            for _ in 0..50 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if engine.session.lock().await.account.is_none() {
                    return true;
                }
            }
            false
        };
        open().await;
        assert!(!comes_back_after(60).await, "not for long enough");
        assert!(comes_back_after(301).await);
        // It goes away twice: from the second time on, but for what was over by then.
        let goes_again_after = |secs: u64| async move {
            engine.set_focused(true);
            engine.set_focused(false);
            engine.away.lock().unwrap().since = Some(crate::now_secs() - secs);
            engine.set_focused(false);
            tokio::time::sleep(Duration::from_millis(300)).await;
            let since = engine.away.lock().unwrap().since.unwrap();
            assert!(crate::now_secs() - since < 5);
            engine.session.lock().await.account.is_none()
        };
        open().await;
        assert!(!goes_again_after(200).await);
        assert!(goes_again_after(301).await);
        // (Nor is it locked at once for the time before it was opened again.)
        open().await;
        engine.set_focused(true);
        assert!(!comes_back_after(5).await);
        let mut s = engine.session.lock().await;
        s.account = None;
        s.prefs.lock_after_secs = None;
        drop(s);
        engine.set_focused(false);
    }
}
