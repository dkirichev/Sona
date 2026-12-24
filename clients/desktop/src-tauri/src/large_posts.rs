//! Room at the relay for everything else.
//!
//! The relay meters what one address sends. Texts, receipts and a call's signals never come near
//! that; stickers in a row to a large group do (nineteen copies each to ten people with two
//! devices), and what an older relay then refuses for the rest of the minute is everything — a
//! text to somebody else, a call. So large envelopes get a share of a minute and no more
//! ([`Client::large_per_minute`]: what every relay takes, or as much as this one says): one
//! that would go over waits here, first in its own mailbox's line, and all the others go.
//!
//! Except while a call's signal waits for that line ([`crate::outbox::may_pass`]): a call does
//! not wait for a picture. What stands before it then goes at once, out of what is left of the
//! relay's measure.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::Envelope;
use tokio::time::Instant;

use crate::*;

const MINUTE: Duration = Duration::from_secs(60);

/// The large ones of the last minute: when, and how long.
type Spent = VecDeque<(Instant, usize)>;

/// A mailbox, as one session's client posts to it.
type Line = (usize, String);

/// The lines a call's signal waits for, each as often as one does.
static WANTED: StdMutex<Vec<Line>> = StdMutex::new(Vec::new());

fn wanted() -> std::sync::MutexGuard<'static, Vec<Line>> {
    WANTED.lock().unwrap_or_else(|e| e.into_inner())
}

fn news() -> &'static tokio::sync::Notify {
    static NEWS: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    NEWS.get_or_init(Default::default)
}

/// A call's signal waits for `mailbox`'s line, until this is dropped: nothing is held back in
/// it.
pub(crate) struct Wanted(Line);

impl Wanted {
    pub(crate) fn new(client: &Arc<Client>, mailbox: &str) -> Self {
        let line = (Arc::as_ptr(client) as usize, mailbox.to_string());
        wanted().push(line.clone());
        news().notify_waiters();
        Self(line)
    }
}

impl Drop for Wanted {
    fn drop(&mut self) {
        let mut all = wanted();
        if let Some(at) = all.iter().position(|line| *line == self.0) {
            all.swap_remove(at);
        }
    }
}

/// Let `wait` pass, or as much of it as passes before a call's signal waits for `mailbox`. (Or
/// before the relay has said how much it takes, if nobody has asked it yet: that may be more.)
pub(crate) async fn held(client: &Arc<Client>, mailbox: &str, wait: Duration) {
    let ask = async {
        if client.large_room_unknown() {
            let _ = client.server_capabilities().await;
            news().notify_waiters();
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(ask);
    let line = (Arc::as_ptr(client) as usize, mailbox.to_string());
    let until = Instant::now() + wait;
    let share = client.large_per_minute();
    loop {
        let heard = news().notified();
        tokio::pin!(heard);
        heard.as_mut().enable();
        if wanted().contains(&line) || client.large_per_minute() > share {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep_until(until) => return,
            () = &mut ask => return,
            () = heard => {}
        }
    }
}

/// What each client has spent.
fn spent() -> std::sync::MutexGuard<'static, HashMap<usize, Spent>> {
    static SPENT: std::sync::OnceLock<StdMutex<HashMap<usize, Spent>>> = std::sync::OnceLock::new();
    let spent = SPENT.get_or_init(Default::default);
    spent.lock().unwrap_or_else(|e| e.into_inner())
}

/// This minute's share is spent, and will be for `left`.
#[cfg(test)]
pub(crate) fn nothing_left_for(client: &Arc<Client>, left: Duration) {
    let mut all = spent();
    let spent = all.entry(Arc::as_ptr(client) as usize).or_default();
    let at = Instant::now() - (MINUTE - left);
    spent.push_back((at, client.large_per_minute()));
}

#[cfg(test)]
pub(crate) fn nothing_left(client: &Arc<Client>) {
    nothing_left_for(client, MINUTE);
}

/// Is there a call, or one being set up?
pub(crate) fn in_call(s: &Session) -> bool {
    s.call.is_some() || s.group_call.is_some()
}

/// `env` is about to be posted. How long it is to wait first; `None`: it goes, and is counted.
/// During a call ([`in_call`]) no more goes than any relay takes: the call needs the line.
pub(crate) fn wait(client: &Arc<Client>, env: &Envelope, in_call: bool) -> Option<Duration> {
    if !client_core::is_large(env) {
        return None;
    }
    let size = env.ciphertext.len();
    let mut share = client.large_per_minute();
    if in_call {
        share = share.min(client_core::LARGE_OF_ANY_RELAY as usize);
    }
    let mut all = spent();
    let line = (Arc::as_ptr(client) as usize, env.to.as_str().to_string());
    let spent = all.entry(line.0).or_default();
    let now = Instant::now();
    if wanted().contains(&line) {
        spent.push_back((now, size));
        return None;
    }
    hold(spent, size, now, share)
}

fn hold(spent: &mut Spent, size: usize, now: Instant, share: usize) -> Option<Duration> {
    while spent.front().is_some_and(|(at, _)| now - *at >= MINUTE) {
        spent.pop_front();
    }
    let sum: usize = spent.iter().map(|(_, size)| size).sum();
    match spent.front() {
        // (Never for ever: alone, one of any size goes.)
        Some((first, _)) if sum + size > share => Some(MINUTE - (now - *first)),
        _ => {
            spent.push_back((now, size));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARE: usize = 3_200_000;

    #[test]
    fn a_minute_never_holds_more_than_its_share_and_everything_goes() {
        let start = Instant::now();
        let (mut spent, mut now, mut went) = (Spent::new(), start, Vec::new());
        // Ten stickers at once to nineteen devices.
        while went.len() < 190 {
            match hold(&mut spent, 40_000, now, SHARE) {
                None => went.push(now),
                Some(wait) => {
                    assert!(wait <= MINUTE);
                    now += wait;
                }
            }
        }
        assert_eq!(went.iter().filter(|at| **at == start).count(), 80);
        for at in &went {
            let minute = went.iter().filter(|t| **t >= *at && **t - *at < MINUTE);
            assert!(minute.count() * 40_000 <= SHARE);
        }
        assert_eq!(now - start, MINUTE * 2);
        // One larger than all of it does not wait for ever.
        assert_eq!(hold(&mut Spent::new(), SHARE * 2, now, SHARE), None);
    }

    /// What waits because the minute is used up goes as soon as the relay has said that it takes
    /// more than any relay does — not during a call.
    #[tokio::test]
    async fn a_relay_that_takes_more_is_asked_when_something_waits() {
        let (client, asked) = crate::call::test_relay::room_recorder();
        asked.answer_unlocks();
        asked.say_large_per_minute(16 * 1024 * 1024);
        nothing_left(&client);
        let env: Envelope = serde_json::from_value(serde_json::json!({
            "to": identity_hash_for("bob"),
            "ciphertext": "x".repeat(40_000),
            "kind": "message",
            "msg_id": "m",
        }))
        .unwrap();
        let long = wait(&client, &env, false).expect("held back");
        assert!(long > MINUTE / 2);
        let released = held(&client, env.to.as_str(), long);
        let released = tokio::time::timeout(MINUTE / 3, released).await;
        released.expect("the relay was asked");
        assert!(wait(&client, &env, true).is_some(), "during a call");
        assert_eq!(wait(&client, &env, false), None);
    }
}
